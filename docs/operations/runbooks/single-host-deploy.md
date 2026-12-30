# Деплой, откат и smoke одного узла (этап 6)

Контракт — [план этапа 6](../../plans/stage-6/single-host.md) п. 5–7. Хост готовит `infra/hosts/single-bootstrap.sh` ([single-host-bootstrap.md](single-host-bootstrap.md)); этот runbook — про каждый релиз после него. Ниже `<domain>`, `<deploy-host>`, `<sha>` — заглушки: настоящие имена живут только в GitHub Environment `production`.

**Статус проверки.** Скрипты проверены только офлайн: `bash -n`, `shellcheck`, `--dry-run` против абзаца «Порядок» ([operations](../README.md), шаг CI `release-order`), unit-тесты `scripts/ci/tests/host_deploy_test.py` и `scripts/ci/tests/deploy_gate_test.py` (`flock` и `setsid` в них заменены заглушками с теми же системными вызовами). Ни один шаг не выполнялся на настоящем хосте: всё, что ниже описывает поведение на сервере, — **не проверено на стенде**, пока первый деплой не пройдёт.

## Команды деплоя, отката и smoke

Обычно их выполняет workflow `.github/workflows/release.yml`; вручную — тем же ключом деплоя (ключ `metrilark-deploy`, forced command шлюза). Запрос — только `SSH_ORIGINAL_COMMAND`, аргументов у шлюза нет.

| Что | Команда |
|---|---|
| Загрузить бандл релиза | `ssh metrilark-deploy@<deploy-host> upload <sha> < bundle.tar.zst` |
| Передать выданные секреты | `ssh metrilark-deploy@<deploy-host> issued < issued.env` |
| Деплой | `ssh metrilark-deploy@<deploy-host> deploy <sha>` |
| Деплой с пересозданием control-pg | `ssh metrilark-deploy@<deploy-host> deploy <sha> --restart-control-plane` |
| Откат на релиз, который уже работал на этом хосте | `ssh metrilark-deploy@<deploy-host> rollback <previous-sha>` |
| Что развёрнуто | `ssh metrilark-deploy@<deploy-host> status` |
| План без изменений (на хосте, оператор `metrilark-ops`) | `sudo bash /var/lib/metrilark/releases/<sha>/scripts/deploy/host-deploy.sh --dry-run <sha>` |
| Журнал прогона (на хосте) | `sudo ls -t /var/lib/metrilark/state/deploy-logs/` |

Smoke после деплоя (job `smoke`, п. 7): `https://app.<domain>/login` → 200; `http://app.<domain>/` → 308 на https; `POST https://ingest.<domain>/v1/events` с пустым телом → 4xx и JSON с полем `code`; `GET https://ingest.<domain>/js/script.js` → 200; заголовок `Strict-Transport-Security: max-age=63072000` без `includeSubDomains`. Красный smoke при коде деплоя 0 → один `rollback <предыдущий sha>`.

## Деплой без ожидания `ci` (`without_ci`)

Ручной запуск `release` на `main` с пустым `rollback_sha` разворачивает HEAD `main`, только если для этого sha есть зелёный `ci` от push. Флаг `without_ci=true` пропускает эту проверку: в журнале появляется `::warning::without_ci: deploying <sha> WITHOUT a green ci run…`, в summary прогона — та же строка. Остальное не меняется: проверка переменных окружения, сборка, push в Docker Hub, бандл, деплой, smoke и откат. Флаг действует только при ручном запуске с `main` и пустом `rollback_sha`; автоматический запуск по `workflow_run` его не видит.

Когда можно: до появления пользователей и данных (первый подъём хоста) или по прямому слову владельца в аварии. Команда: `gh workflow run release.yml --repo Klukvas/metrilark --ref main -f without_ci=true`.

`ci` от push того же sha всё равно идёт. Если он зелёный, `workflow_run` запускает обычный автоматический релиз того же sha: образы собираются и пушатся заново под теми же тегами, шлюз отбрасывает загрузку бандла (`release <sha> is the deployed one: it is kept`), а `deploy <sha>` проходит весь план ещё раз на уже развёрнутом бандле: pull по тем же digest, backup, миграции без изменений, перезапуск worker, api, ingest, web и Caddy (короткий перерыв). Если `ci` красный, автоматический релиз не запускается, на хосте остаётся то, что развёрнуто вручную; исправление идёт обычным путём.

## Проверка переменных до сборки

Первым после шага Plan идёт шаг «Every Environment value the run needs is set» в `release.yml`: до сборки образов он проверяет, что не пусты все переменные и секреты, которые workflow использует дальше, и при пустых падает одной строкой `Environment production lacks (…): ИМЯ ИМЯ …` — только имена, значения нигде не печатаются. Для деплоя это 15 переменных и 11 секретов окружения `production` ([план](../../plans/stage-6/single-host.md) п. 15.9); для отката (`rollback_sha`) — `DEPLOY_HOST`, `DEPLOY_PORT`, `DEPLOY_USER`, `DEPLOY_KNOWN_HOSTS`, `DEPLOY_SSH_KEY` и `DOMAIN_APP`, `DOMAIN_INGEST` (job `smoke` запускается и после отката и берёт оба домена); прогон, который ничего не развёртывает (`mode=skip`), его не запускает. `HOST_SIZE` необязателен и не проверяется. Проверки дальше по ходу (`DOCKERHUB_*`, `DEPLOY_*`, выданные секреты, форма `DEPLOY_KNOWN_HOSTS`, форма age-ключа владельца) остаются: этот шаг проверяет только пустоту.

## Отчёты об ошибках (Sentry)

Секрет `SENTRY_DSN_BACKEND` окружения `production` ([ADR-0012](../../adr/0012-error-monitoring.md)): необязателен, шаг проверки переменных его не требует; в `manifest.toml` не входит и шлюзу `issued` не передаётся. Нет секрета или он пустой — `api`, `ingest`, `worker`, `salt-rotator` получают `METRILARK__SENTRY__DSN=off`. Иначе — https DSN проекта Sentry в регионе ЕС (`https://<key>@<host>.de.sentry.io/<project>`); другой адрес `sentry.io` и большинство значений неверной формы валят шаг рендера до сборки образов, значение в ошибке не печатается; окончательно адрес проверяет сам сервис при старте. `METRILARK__SENTRY__RELEASE` — `metrilark@<sha>`, задаётся сам.

- **Включить:** `gh secret set SENTRY_DSN_BACKEND --env production -R <repo>` (значение вводит владелец). Значение берёт **следующий релиз с новым sha**: повторный запуск `release` для уже развёрнутого sha ничего не меняет — шлюз оставляет прежний бандл (`the upload discarded`).
- **Выключить:** сразу, без деплоя — отключить DSN (client key) в Sentry: события отвергаются. На хосте — удалить секрет (`gh secret delete SENTRY_DSN_BACKEND --env production -R <repo>`) и выпустить следующий релиз. Не сохраняйте `off` значением секрета: GitHub начнёт маскировать каждое «off» в журналах.
- **Откат** на прежний релиз берёт его собственный `compose.json`: там тот DSN, с которым релиз собирали, а у релизов до этой настройки переменных `METRILARK__SENTRY__*` нет.
- **Проверить после деплоя** (на хосте): `sudo grep -c 'METRILARK__SENTRY__DSN": "https://' /var/lib/metrilark/releases/<sha>/single/compose.json` → `4`; сами события появляются в Sentry только при ошибке уровня `ERROR`.
- **Проверить доставку** (на хосте, от root): `docker exec metrilark-worker-1 metrilark sentry check` — берёт `METRILARK__SENTRY__*` и `METRILARK__ENV` контейнера текущего релиза, базу и другие секреты не читает и шлёт одно синтетическое событие (`code=sentry_check`, `service=cli`). `error report accepted by the receiver` — принято; `error reporting is off …` — DSN не задан, ничего не отправлено (код 0). Ненулевой код: `sentry_check_refused` (строкой выше HTTP-статус), `sentry_check_not_delivered` (нет ответа за 6 с, а также сразу при ошибке DNS, TLS или соединения), `sentry_configuration_invalid`. DSN не печатается.
- **Почему секрет, а не variable.** Журнал Actions публичен, а значения variables GitHub печатает в заголовке `env:` шага. Зная DSN, любой может засорить проект чужими событиями; если это случилось, замените client key в Sentry.

## Вход через Google

Секреты `GOOGLE_OAUTH_CLIENT_ID` и `GOOGLE_OAUTH_CLIENT_SECRET` окружения `production` ([ADR-0014](../../adr/0014-google-sign-in.md)): необязательны, но только вместе. Нет обоих — вход выключен (`METRILARK__AUTH__GOOGLE__CLIENT_ID=off`), в файле секрета слово `disabled`, API его не открывает. Есть один — релиз падает на шаге «Google sign-in has both secrets or neither» до сборки образов и называет недостающий; там же проверяется форма обоих, значения не печатаются.

Client id попадает в `compose.json` релиза. Секрет клиента — нет: он идёт через `issued` шлюза в `/etc/metrilark/store/issued.env` и файлом `/etc/metrilark/secrets/google-oauth-client-secret` в контейнер `api`.

**Включить** (по порядку):

1. Один раз переустановить шлюз (следующий раздел). Прежний шлюз не знает имени `google-oauth-client-secret`: релиз с заданным секретом он отклонит на шаге «Hand over the issued secrets» (код 2), на хосте останется прежний релиз. Пока секреты не заданы, релизы проходят и с прежним шлюзом.
2. В Google Cloud, по порядку (названия разделов и требования — в документации Google):
   - сначала должна открываться публичная страница политики конфиденциальности Metrilark: ссылка на неё нужна для экрана согласия;
   - настроить экран согласия (consent screen): название, домашняя страница, ссылка на политику, домен, права только `openid`, `email`, `profile`; затем опубликовать его. Нужна ли проверка со стороны Google — см. документацию Google;
   - создать клиент Web application с одним адресом возврата `https://<domain>/auth/google/callback`.
3. Подряд: `gh secret set GOOGLE_OAUTH_CLIENT_ID --env production -R <repo>` и `gh secret set GOOGLE_OAUTH_CLIENT_SECRET --env production -R <repo>` (значения вводит владелец). Релиз, начатый между ними, упадёт до сборки.
4. Выпустить **новый коммит** в `main`. Повторный `release` уже развёрнутого sha вход не включит: шлюз оставляет прежний бандл, а с ним и `off`. У нового sha другой тег образа и другой client id, поэтому `api` пересоздаётся сам; отдельный перезапуск не нужен.
5. Проверить: `curl -fsS https://<domain>/api/auth/methods` → `"google":true`; затем войти через Google. В логах `api` нет `google_client_rejected`.

**Сменить секрет клиента:** добавить новый в Google Cloud, `gh secret set GOOGLE_OAUTH_CLIENT_SECRET …`, выпустить новый коммит, проверить вход, затем удалить старый в Google Cloud. Повторный `release` того же sha перепишет файл секрета, но сервисы не перезапустит: `api` продолжит работать со старым значением до пересоздания контейнера.

**Выключить:** удалить оба секрета (`gh secret delete … --env production -R <repo>`) и выпустить новый коммит. Срочно — удалить client secret в Google Cloud: вход через Google перестанет завершаться, пароли работают. Доставленный файл секрета на хосте остаётся: автоматический откат может вернуть релиз, где вход включён, и без файла `api` не стартует. Поэтому после выключения секрет нужно отозвать в Google Cloud.

**Откат** на прежний релиз берёт client id из его `compose.json`, а секрет — текущий файл на хосте. Preflight деплоя отказывает (код 2, ничего не изменено), если у релиза есть client id, а секрета нет ни в `issued.env`, ни в файле.

Не проверено на стенде: доставка секрета настоящим шлюзом и вход с настоящим Google.

## Переустановить шлюз

Релиз не обновляет `/usr/local/sbin/metrilark-deploy-gate`: его ставит только bootstrap или оператор. Нужно, когда меняется `scripts/deploy/deploy-gate.sh`; для входа через Google — один раз. Новая версия лежит в каждом бандле, поэтому сначала должен пройти релиз с нужным коммитом. Делать, когда ни один `release` не идёт.

На хосте под `metrilark-ops`:

```sh
SHA=<sha из current= в status>
NEW=/var/lib/metrilark/releases/$SHA/scripts/deploy/deploy-gate.sh
sudo grep -c google-oauth-client-secret "$NEW"   # не 0: в бандле нужная версия
sudo bash -n "$NEW"
sudo install -o 0 -g 0 -m 0755 "$NEW" /usr/local/sbin/metrilark-deploy-gate.new
sudo mv -f /usr/local/sbin/metrilark-deploy-gate.new /usr/local/sbin/metrilark-deploy-gate
sudo cmp "$NEW" /usr/local/sbin/metrilark-deploy-gate && echo ok
```

Затем с машины, где есть ключ деплоя: `ssh metrilark-deploy@<deploy-host> status` → `current=<sha>`. Правило sudo и ключ не меняются. Новый шлюз принимает и релизы без секрета Google. Не проверено на стенде.

## Размер хоста

Variable `HOST_SIZE` окружения `production` ([план](../../plans/stage-6/single-host.md) п. 16): пусто или нет — полный размер (32 ГБ); `small` — сервер на 16 ГБ (ClickHouse 6g, control-pg 1536m, journal-pg-a 1536m, worker 768m; лимиты в сумме 13 184 MiB при бюджете 13 312 MiB). Вне контейнеров на ОС, Docker и page cache остаётся ≈ 2 GiB (сервер «16 ГБ» видит ≈ 15,2–15,6 GiB), swap бутстрап не настраивает; лимиты — потолки, не расход. Любое другое значение валит шаг рендера в CI до сборки образов. Размер задаётся **до первого деплоя** и совпадает с рендером бутстрапа: смена на живом хосте меняет compose-хеш ClickHouse (data-шаг откажет, `clickhouse_compose_guard`, runbook [clickhouse-lts](clickhouse-lts.md)) и файлы памяти control-pg (нужен `--restart-control-plane`) и journal-pg-a. Проверено только локально, в одноразовом контейнере (план, п. 16.8). Не проверено на стенде: память под реальными слияниями и бэкапами, память бэкендов PostgreSQL над партициями, задержка записи журнала на shared vCPU. Системные логи ClickHouse без TTL растут на диске (п. 16.9) — следить за свободным местом.

**Проверка памяти сервера.** CI записывает размер (`full` при пустом `HOST_SIZE`) и его бюджет памяти (`infra/render.py single [--size …] --budget`: 28 672 MiB для полного, 13 312 MiB для `small`) в `release.json` бандла (`bundle.sh --host-size --memory-budget-mib`; рендер от этого не меняется). Preflight хоста до любого изменения читает `MemTotal` из `/proc/meminfo` и отказывает (код 2, `refused: host size '<размер>' budgets <бюджет> MiB … needs <бюджет + 2048> MiB … but this server has <найдено> MiB: set the Environment variable HOST_SIZE …`), если `MemTotal` меньше бюджета плюс 2048 MiB запаса на систему. Запас выбран по п. 16: сервер «16 ГБ» показывает 15,2–15,6 GiB — `small` (13 312 + 2048 = 15 360 MiB) проходит; сервер «32 ГБ» показывает ≈ 30,5–31,3 GiB — полный размер (28 672 + 2048 = 30 720 MiB) проходит; полный размер на сервере 16 ГБ и `small` на 8 ГБ — отказ. Что делать при отказе: задать variable `HOST_SIZE` по размеру сервера (`small` для 16 ГБ) и повторить, либо взять сервер с большей памятью. Если `/proc/meminfo` не читается как одно число (`MemTotal`) или в `release.json` нет размера и бюджета (бандл собран старым `bundle.sh`), либо бюджет длиннее 8 цифр, preflight тоже отказывает: релиз не выкатывается непроверенным. Кроме того, preflight складывает `mem_limit` всех сервисов `single/compose.json` релиза (`<число>m` или `<число>g`; сервис без лимита или с нечитаемым лимитом — отказ) и отказывает, если сумма больше бюджета из `release.json`: полный рендер с бюджетом `small` не доходит до хоста (при отказе задайте `HOST_SIZE` одинаково для рендера и бюджета и соберите релиз заново). Резерв памяти под kernel crash dump может сделать так, что сервер «16 ГБ» покажет меньше 15 360 MiB, и тогда проверка откажет `small` — на реальном сервере не проверено. Проверено только тестами на подставном `meminfo`; не проверено на стенде: что `MemTotal` реальных серверов укладывается в названные границы.

## Ключ деплоя = root на хосте

Шлюз запускает от root скрипты из загруженного бандла (`host-deploy.sh`, `host/apply.sh`, compose-файл). `release.json` хеширует только сам бандл и ни к чему внешнему не привязан. Значит, **кто держит ключ деплоя CI, тот root на этом хосте**: он может загрузить свой бандл и выполнить его.

- Что ограничивают forced command, отсутствие shell, закрытая грамматика, лимит загрузки и блокировка: ошибки и случайное злоупотребление. Решительного владельца ключа они не останавливают.
- При подозрении на утечку ключа считать скомпрометированным **хост**, а не только ключ:
  1. удалить файл `/etc/ssh/authorized_keys.d/metrilark-deploy` — новые входы по ключу прекращаются;
  2. уже запущенный отсоединённый прогон это не останавливает: найти его — `sudo pgrep -af 'host-deploy.sh'` (и журнал в `/var/lib/metrilark/state/deploy-logs/`), остановить — сигналом всей сессии, не одному процессу: `sudo kill -TERM -- -<pgid>` (`<pgid>` — вторая колонка `ps -o pid,pgid,args -p <pid>`; обычный `kill <pid>` остановит только оболочку, а запущенный ею дочерний `docker` продолжит работу), затем прочитать `status`; **не проверено на стенде**; блокировку `/run/metrilark-deploy-gate.lock` он держит до выхода;
  3. просмотреть `/var/lib/metrilark/releases.log`, журналы прогонов и каталоги `/var/lib/metrilark/releases/*` на незнакомые sha;
  4. сменить каждое значение из `/etc/metrilark/store/generated.env` и `/etc/metrilark/store/issued.env` (у выдавших их сервисов — тоже), выпустить новый ключ деплоя (`DEPLOY_SSH_KEY` и файл ключа);
  5. если незнакомый релиз запускался — пересобрать хост с нуля по [single-host-bootstrap.md](single-host-bootstrap.md) и восстановить данные из бэкапа: root-доступ мог оставить что угодно.
- Подписи нет сознательно: ключ подписи лежал бы в том же хранилище секретов CI. Вариант на потом (day 2): отдельная подпись над `release.json` ключом, закреплённым при bootstrap и хранящимся вне CI; шлюз проверяет её до распаковки.

## Шлюз `metrilark-deploy-gate`

Исходник — `scripts/deploy/deploy-gate.sh`. Принимает ровно одну из строк:

```
upload <sha>
issued
deploy <sha>
deploy <sha> --restart-control-plane
rollback <sha>
status
```

`<sha>` — 40 строчных hex-символов. Иное (пустая строка, длиннее 128 символов, символ вне `[a-z0-9 -]`, лишнее слово, аргумент у самого шлюза) — строка `deploy-gate: request refused` и код 1; запрос и stdin никогда не печатаются.

- `upload`: сначала проверка места — на файловой системе `/var/lib/metrilark/releases` должно быть свободно ≥ 2 GiB (распакованный лимит 1 GiB + запас 1 GiB), иначе код 2. Stdin ≤ 256 MiB (tar.zst), распакованный tar ≤ 1 GiB; сжатый поток и tar идут только через pipe, на диск пишется только дерево, в новый каталог `releases/.incoming-<sha>.*`. Ссылки, абсолютные пути, `..`, устройства, превышение лимита — отказ (код 2), каталог удаляется целиком. Остатки прерванной загрузки (`.incoming-*`) удаляются под блокировкой следующей. `release.json` должен назвать этот `<sha>` и sha256 каждого файла дерева: файл лишний, отсутствующий или изменённый — отказ (код 2). Preflight `host-deploy.sh` повторяет ту же сверку перед каждым деплоем и откатом. Затем каталог встаёт на место `releases/<sha>`; если `<sha>` развёрнут (`current=` или `/opt/metrilark` указывают на него), остаётся развёрнутая копия, загрузка отбрасывается.
- `issued`: stdin ≤ 64 KiB, строки `<имя manifest>=<значение>`, каждое из имён ровно один раз, значение — печатные ASCII до 4096 байт: `s3-exports-access-key-id`, `s3-exports-secret-key`, `s3-evidence-access-key-id`, `s3-evidence-secret-key`, `s3-backup-access-key-id`, `s3-backup-secret-key`, `smtp-username`, `smtp-password`, `clickhouse-backup-age-recipient`, `dns-acme-token`; `google-oauth-client-secret` — не больше одного раза, строки может не быть. Файл `/etc/metrilark/store/issued.env` заменяется целиком (0600 root, временный файл и rename). Имя GitHub → manifest: нижний регистр, `_` → `-`; исключения `DNS_ACME_TOKEN` → `dns-acme-token`, `OWNER_RECOVERY_AGE_RECIPIENT` → `clickhouse-backup-age-recipient`.
- `status`: блокировку не берёт и не ждёт. Ровно одна строка `current=<sha>` или `current=none`, затем `kept=<sha>` на каждый сохранённый релиз. `current=` — содержимое `/var/lib/metrilark/state/current`, которое пишет только шаг `record` (атомарно, после всех проверок); упавший релиз туда не попадает, автоматический откат записывает прежний sha. Секретов в выводе нет.
- `deploy`, `rollback`: `releases/<sha>/scripts/deploy/host-deploy.sh` запускается отсоединённо: своя сессия (`setsid -w`, шлюз ждёт именно её), пустое окружение (только фиксированный `PATH`), stdin `/dev/null`, вывод — в `/var/lib/metrilark/state/deploy-logs/<UTC>-<verb>-<sha>.log` (0600 в каталоге 0700, хранятся 30 последних, каждый не больше 16 MiB: дальше одна строка об обрезке, прогон продолжается). Шлюз пересылает журнал в сессию, пока она жива, и выходит с кодом `host-deploy.sh`. Оборванная сессия или отменённый job CI прогон не останавливают; блокировку держит сам прогон до своего конца. После обрыва исход виден по `status` и журналу.
- Один запрос за раз (`flock /run/metrilark-deploy-gate.lock`): пока он занят, `upload`, `issued`, `deploy`, `rollback` сразу выходят с кодом **75** и ничего не меняют, в очередь не встают.

## Что делает `host-deploy.sh`

Вывод — только `step <имя>: <что>` перед каждым шагом и в конце `result: ok release=<sha>` или `result: failed step=<имя> exit=<код>` (при упавшем автоматическом откате добавляется ` rollback-step=<шаг отката>`); подробности и ошибки — в stderr, через шлюз всё попадает в один журнал. Секреты не печатаются и не попадают в аргументы процессов: значения идут через pipe в stdin одноразовых контейнеров и лежат только в файлах 0600 root.

| Шаг | Первый запуск | Следующие |
|---|---|---|
| preflight | нет файлов `/etc/metrilark/node-environment`, `recovery.json`, `recovery-compare.json`; root; `flock /run/metrilark-deploy.lock` (занят → 75); бандл целый по `release.json`; проверка заглушек рендера (правило ниже); `compose-profiles` = `single`; есть `/etc/metrilark/escrow-recipient`; все выданные секреты есть; при заданном client id Google есть и его секрет; версия SDK одна в `package.json`, `app.sdk_releases`, `sdk_release.sql`; память сервера (правило ниже): `MemTotal` ≥ бюджет релиза + 2048 MiB; ≥ 10 GiB свободно; guard образа ClickHouse | то же |
| pull | `docker pull` по digest из `images.lock`, локальный тег, сверка ID; прочие закреплённые образы рендера; guard control-pg (пересоздание — только с `--restart-control-plane`, и не во время копии pgBackRest; смена мажора PostgreSQL — отказ) | то же |
| secrets | `host_secrets.py generate` → `/etc/metrilark/store/generated.env`; эскроу `host/single-escrow.sh` (сбой → код 2, данных ещё нет); `release_secrets.py tar --node single` → `/etc/metrilark/secrets` (каждый файл через rename) | дописываются только недостающие значения; файлы секретов, которых больше нет в manifest, называются в журнале и остаются: удаляет человек |
| install | `/opt/metrilark` → `releases/<sha>/single` (ссылка, через rename); бинарники актёров; `host/apply.sh` через `/opt/metrilark` | то же |
| backup | решает состояние системы, не `releases.log`: нет `/srv/control-pg/PG_VERSION` → пропуск | нет маркера `/var/lib/metrilark/backups/pgbackrest-detached` (repo2 ещё не отсоединён, значит stanza ещё не создавалась: первый запуск оборвался между initdb и `stanza-create`) → пропуск с записью в журнале; иначе `pgbackrest --repo=1 info`: stanza нет → пропуск; stanza есть, но ни одна миграция control-pg ещё не прошла успешно (первый запуск оборвался после `stanza-create`: нет таблицы `_sqlx_migrations` или в ней нет успешных строк) → пропуск; иначе `host/backup.sh pg` до миграций. Ответ pgBackRest или базы не прочитан → сбой (код 3), без миграций |
| data | проверка `config --hash`: копия сервиса control-pg из рендера (без портов, `depends_on`, сетей) создаётся, не запускаясь, в одноразовом проекте `metrilark-hash-probe` и удаляется; guard control-pg по хешу Compose; сервис ClickHouse не меняется; initdb control-pg и journal-pg-a (тот же образ, uid сервиса, пароль из stdin, `--encoding=UTF8 --locale=en_US.utf8`; uid слота журнала нет в passwd образа, поэтому initdb получает его через `libnss_wrapper`); `up --wait --no-deps`; базы `metrilark` и `metrilark_journal`, если их нет; `host/backup.sh repo-detach 2` (пока в repo1 нет stanza и ничего не архивировано, очередь WAL не ждётся: сегменты остаются в `pg_wal` и уходят после `stanza-create`); `stanza-create` (пока блокировку stanza держит `archive-push`, код 50, — повтор с паузой 2 с, до 30 раз); `host/backup.sh check` (код 82, сегмент WAL не дошёл за `archive-timeout`, — ещё одна проверка: `stanza-create` мог перехватить блокировку у `archive-push`, и сегмент уходит со следующей попытки PostgreSQL) | PGDATA с `PG_VERSION` не трогается (и после прогона, оборвавшегося между двумя initdb: второй initdb делается, первый кластер остаётся); repo2 остаётся отсоединённым по маркеру |
| migrate | `migrate`, `migrate-journal` (только expand), пароли логинов; journal-init слота A; `ledger_cursor_bootstrap`; строки `sdk_release`; конфиги актёров обоих слотов; слот репликации `journal_standby`, `pg_basebackup -S` без `--write-recovery-conf` (пароль не попадает в `postgresql.auto.conf`; `primary_conninfo` и `primary_slot_name` journal-pg-b получает в командной строке из рендера), `standby.signal`, ожидание streaming; guards | миграции, пароли, `sdk_release`; конфиги — только при изменении; слот B — см. «Потерянный слот» |
| migrate-clickhouse … tracker-alias | как в абзаце «Порядок»: worker (`127.0.0.1:9103/readyz`), api (`:9101`), ingest (`:9102`, затем HTTPS через Caddy, если он уже с сертификатом), web, caddy (до 300 попыток без сертификата), публикация `/js/v<версия>/script.js` и алиас | то же |
| record | `/var/lib/metrilark/releases.log`; хранятся 3 последних релиза, остальные удаляются вместе с образами; висящие образы — `docker image prune`; тома — никогда (сбой очистки — предупреждение в журнале, не сбой релиза); последним — `/var/lib/metrilark/state/current` (только здесь) | то же |

Откат (`rollback <sha>`): preflight (sha должен быть в `releases.log` — релиз, который ни разу не работал на этом хосте, отклоняется кодом 2; бандл целый) → restore (ссылка на старый релиз, его бинарники, `host/apply.sh`; control-pg не пересоздаётся) → tracker-alias → caddy → web → ingest → api → worker → record. Ни data, ни миграций: схема не откатывается, глубина — один релиз.

### Правило проверки заглушек рендера

Один сканер на обе стороны — `scripts/deploy/placeholder-scan.sh <каталог single/>`: его вызывает сборщик бандла в CI и preflight из бандла. Код 0 — чисто; 1 — найдены заглушки, имена файлов (без содержимого) в stderr; 2 — неверный вызов или каталог не читается. Эталон — `scripts/release.sh`: `grep -l PENDING` только в `*/compose.json`. Здесь строже:

1. `single/compose.json`: `PENDING|\.invalid([^A-Za-z0-9-]|$)|registry-namespace-placeholder`.
2. Остальные **отрендеренные** файлы `single/`: `PENDING-[0-9]|\.invalid([^A-Za-z0-9-]|$)|registry-namespace-placeholder`. Заглушка значения в этом репозитории всегда имеет вид `PENDING-<цифры>…`.
3. Файлы из массива `COPIED_FILES` сканера — побайтные копии скриптов репозитория (список рендера `single_copies` в `infra/render_single.py`): это код, проверенный sha256 через `release.json`, и его собственные проверки называют эти слова (`host/single-escrow.sh` отвергает значения `*.invalid*`). Не сканируются; расхождение списка с рендером ловит тест в CI.
4. `host/installimage.conf` исключён по имени: в нём имя образа ОС (`IMAGE PENDING-6-01`), которое владелец даёт при установке; его читает только bootstrap, деплой — никогда.

Исключений для ключей нет (repo2 — тоже).

### Потерянный слот B

`max_slot_wal_keep_size = 4GB`: отставший standby может потерять слот (`wal_status = 'lost'`). Тогда шаг migrate:

1. проверяет, что journal-pg-a — primary (`pg_is_in_recovery() = false`), а в PGDATA слота B, если там кластер, есть `standby.signal`. Иначе (был failover, B повышен) — отказ, код 2, ничего не тронуто: решает человек;
2. останавливает journal-guard-b и journal-pg-b;
3. удаляет слот `journal_standby` и создаёт заново (потерянный слот basebackup не обслуживает);
4. очищает только PGDATA слота B, делает `pg_basebackup -S` и ждёт streaming.

## Коды выхода

| Код | Значение | Что делать |
|---|---|---|
| 0 | релиз развёрнут | smoke |
| 1 | неверный вызов | исправить вызов |
| 2 | отказ, **ничего не изменено**: любой сбой preflight, отказ guard в pull, отказ эскроу в secrets; `/opt/metrilark`, контейнеры и данные не тронуты (pull мог добавить образы, secrets — недостающие сгенерированные значения, которыми ещё никто не пользуется); у шлюза — отклонённые загрузка или `issued` | причина в журнале; повторить после исправления |
| 3 | сбой или отказ начиная с шага install, до перезапуска приложений (`/opt/metrilark` уже новый; схема могла расшириться, работающие приложения с ней совместимы) | см. «После кода 3» ниже |
| 4 | сбой шага приложений, автоматический откат на предыдущий релиз прошёл | хост на старом релизе; второго отката не делать |
| 5 | автоматический откат (любой его шаг, включая preflight) или ручной откат не прошёл, не записан `releases.log`, или откатываться некуда (первый релиз) | нужен человек: `status`, журнал прогона, `docker ps`, логи сервисов |
| 75 | занято: идёт другой запрос; ничего не изменено | повторить позже |

Какой шаг каким кодом может закончиться:

| Шаг | Коды |
|---|---|
| (вызов, блокировка) | 1, 2 (не root, файлы тестовой машины), 75 |
| preflight | 2 |
| pull, secrets | 2 (отказ), 3 (прочий сбой) |
| install, backup, data, migrate, migrate-clickhouse | 3 |
| worker, api, ingest, web, caddy, tracker-alias | 4 (откат прошёл), 5 (откат не прошёл или откатываться некуда) |
| record | 5 |
| откат по запросу: preflight / остальные шаги | 2 / 5 |

## После кода 3

Код 3 даёт любой сбой шагов `install`, `backup`, `data`, `migrate`, `migrate-clickhouse` (а также сбой `pull` и `secrets`, кроме их отказов, которые дают 2). Состояние хоста:

- Ссылка `/opt/metrilark` уже указывает на новый релиз, если шаг `install` дошёл до конца (его ошибка может оставить ссылку и на старом). Миграции могли пройти полностью или частично; они только расширяют схему (`migrate-journal` — только expand) и **назад не откатываются**.
- Приложения (worker, api, ingest, web, caddy) ещё не перезапускались и работают на прежнем релизе; `status` по-прежнему печатает `current=<прежний sha>`, потому что `current` пишет только шаг `record`. Автоматического отката нет: `release.yml` на код 3 печатает «no rollback is sent» и завершается красным.
- Сервисы данных и клиенты миграций уже могли быть запущены по конфигурации нового релиза.

Что делает оператор:

1. Прочитать причину в журнале прогона (`sudo ls -t /var/lib/metrilark/state/deploy-logs/`, последняя строка `result: failed step=<шаг> exit=3`) и в `status`.
2. Выбор первый — исправить причину и **повторить деплой того же коммита**: `deploy <sha>` (из CI — перезапуск прогона). Каждый шаг определяет сделанное по состоянию системы и повторяется безопасно; повторный запуск идёт с шага `preflight`.
3. Выбор второй — **вернуть приложения на прежний релиз** командой `rollback <прежний sha>` (sha из `current=` или `kept=` в `status`; релиз должен быть в `/var/lib/metrilark/releases.log`, иначе отказ с кодом 2; для первого релиза откатываться некуда). Откат переключает ссылку на прежний релиз, возвращает его бинарники и перезапускает caddy, web, ingest, api и worker прежнего релиза; шагов `data` и миграций в нём нет, схема остаётся расширенной (приложения прежнего релиза с ней совместимы по построению expand-only миграций), control-pg не пересоздаётся.
4. `/opt/metrilark` и `current` руками не править: ссылку возвращает откат, `current` пишет только шаг `record`.

## План `internal` для своей организации

Когда: организация оператора создана обычной регистрацией, в ней есть первый проект (trial уже начат), и ей нужны приём без квоты и платные сроки хранения без оплаты. Команда пишет в production-БД: только по явному «да» владельца, не из деплоя. Организациям клиентов план не назначать.

1. Взять UUID организации: `SELECT id, name, lifecycle_state FROM public.organization WHERE name = '<название>';` (psql под `postgres` в контейнере control-pg). Строк несколько — сверить `created_by`.
2. Проверить, что незавершённого checkout нет (там же, только чтение): `SELECT id, plan_id, created_at, expires_at FROM public.checkout WHERE organization_id = '<uuid>' AND state = 'pending';` → ноль строк. Есть строка — команду не запускать, дождаться, пока checkout выйдет из `pending` (срок не больше 24 ч), и проверить снова. До напечатанного `effective_from` новый checkout не начинать. Почему: checkout, оплаченный между командой и её часом начала, оставит платную организацию без квоты до следующей версии плана, потому что лимиты `internal` вступают в силу позже лимитов купленного плана. Сама команда этого не видит: у `cp_operator_cli` нет доступа к `checkout`.
3. На хосте от root запустить одноразовый контейнер образа приложения в сетевом пространстве control-pg: hba пускает `cp_operator_cli` только с `127.0.0.1`. Пароль идёт через stdin и не попадает ни в аргументы, ни в историю.

   ```sh
   set -o pipefail
   ORG_ID=<uuid организации>
   RELEASE=/var/lib/metrilark/releases/<sha из current= в status>
   APP_IMAGE="$(docker inspect --format '{{.Config.Image}}' metrilark-worker-1)"
   cat /etc/metrilark/store/generated.env /etc/metrilark/store/issued.env \
     | python3 -I "$RELEASE/scripts/release_secrets.py" value control-pg-cp-operator-cli \
     | docker run --rm --interactive --network container:metrilark-control-pg-1 --read-only \
         --cap-drop ALL --security-opt no-new-privileges --user 65532:65532 \
         -e METRILARK__OPERATOR_DB__HOST=127.0.0.1 -e METRILARK__OPERATOR_DB__PORT=5432 \
         -e METRILARK__OPERATOR_DB__DATABASE=metrilark \
         -e METRILARK__OPERATOR_DB__PASSWORD_FILE=/dev/stdin \
         "$APP_IMAGE" metrilark org set-plan --org "$ORG_ID" --plan internal --reason "<причина>"
   ```

4. Ответ `organization plan set: from=trial to=internal version=<n> effective_from=<час UTC>`: до этого часа действует прежний план, истёкший trial до него отвечает 429. `organization plan already internal: nothing changed` — план уже назначен, записи нет. При потере ответа повторить команду: второй версии она не создаст.
5. После `effective_from` проверить `SELECT billing_state FROM public.organization_billing_state WHERE organization_id = '<uuid>';` → `internal`, экран потребления и приём. Аудит: `org.set_plan` в `operator_event` (с причиной) и `subscription.plan_changed` в журнале организации. В причину не писать имён и адресов.

Отказы ничего не пишут: `organization_not_found`; `organization_not_active` — удалена или удаляется; `organization_has_no_plan` — сначала создать первый проект; `organization_has_paid_plan` — у организации был или есть платный план; `plan_changed_concurrently` — перечитать состояние и повторить; `operator_permission_denied`, `org_set_plan_failed` — смотреть control-pg. Команды обратного перевода нет; строки `plan_version` руками не править.

**Организацию, которая хоть раз была платной, эта команда перевести не может.** Отмена подписки не пишет новую версию плана: последней остаётся платная, и отказ `organization_has_paid_plan` сохраняется и после отмены.

Откат релиза: после `set-plan` команда `org internal-create` предыдущего бинарника отвечает `probe_organization_conflict`; это касается только её.

## Токен DNS-01 (`DNS_ACME_TOKEN`)

Caddy заказывает сертификаты по ACME DNS-01 через API Cloudflare (`dns cloudflare {file./run/secrets/dns-acme-token}`; значение `domains.acme_dns_provider = "cloudflare"` у single, образ Caddy собран с модулем `github.com/caddy-dns/cloudflare` v0.2.4). Секрет GitHub Environment `DNS_ACME_TOKEN` — это **API-токен Cloudflare, ограниченный одной зоной** (Zone Resources: Include, Specific zone, `<domain>`), с правами, которые требует README модуля: `Zone.Zone:Read` и `Zone.DNS:Edit` (в интерфейсе Cloudflare: Zone / Zone / Read и Zone / DNS / Edit). Один токен вместо двух (отдельные Zone- и DNS-токены модуль считает устаревшими). Почему не Hetzner DNS: зона зарегистрирована в Cloudflare Registrar, он закрепляет свои серверы имён, а Hetzner DNS отказывает в зоне для поддомена («Invalid Domain»). Записи A/AAAA для `DOMAIN_APP` и `DOMAIN_INGEST` создаются в режиме **«только DNS»** (серое облако, без проксирования): иначе трафик пойдёт через Cloudflare, а не на сервер. Модуль Cloudflare проверяет форму токена при старте и при неверной форме печатает в ошибке **всё значение** целиком, поэтому секрет должен быть одним однострочным API-токеном Cloudflare и ничем другим (ни пары «имя=значение», ни перевода строки, ни чужого ключа). Не проверено на стенде: реальный заказ сертификата (нужны зона, токен и сервер).

## Первый запуск: на что смотреть

- `step data` создаёт кластеры. Если в PGDATA есть файлы, но нет `PG_VERSION`, скрипт останавливается и ничего не удаляет: разобраться руками.
- Слот B. «Готов» — строка `application_name = 'journal_standby'`, `state = 'streaming'` в `pg_stat_replication` на journal-pg-a. Одноразовый контейнер `pg_basebackup` берёт адрес `journal-pg-b` в сети `metrilark_data` (`--ip`), потому что hba журнала пускает `replication replicator` только с него.
- Синхронный режим журнала. При первой установке шаг migrate сам включает `synchronous_standby_names = 'journal_standby'`, как только слот B догнал, и ждёт `sync_state = 'sync'`; guard стартует после этого. Если параметр остался пустым, guard пишет `degraded` и возвращается не раньше чем через 5 минут, а worker всё это время отвечает 503 на `/readyz` (`cycle_alive: failed`): ingest, который публикует режим, стартует после него.
- Конфиги актёров: `node_incarnation` обоих слотов — `journal_meta.incarnation` активного источника. Актёр на standby этот ключ не сверяет (crates/ingestion/src/journal_readback/run.rs, `check_role`); копия квитанции bootstrap в `receipts_dir` слота B не нужна: `receipts_dir` — каталог, куда актёр пишет свои квитанции (владелец — uid слота, 0700).
- Сертификат: первый заказ DNS-01 может занять минуты; шаг caddy ждёт до 300 попыток. Если проверка HTTPS не прошла или Caddy не стартовал, журнал прогона показывает конец его stderr (до 40 строк; без строк с частью DNS-токена и без имени зоны).
- Приёмка (п. 6): хотя бы один раунд жизненного цикла журнала дошёл до `complete`.

## Что покажет только настоящий хост (не проверено на стенде)

- В Python хоста есть `tarfile` с `filter=` (без него шлюз отклоняет любую загрузку).
- `config --hash` совпадает с меткой контейнера, когда `/opt/metrilark` — ссылка; проба `metrilark-hash-probe` создаётся и удаляется.
- Шаги от data до record (pgBackRest — с repo1 в одноразовом Garage на раннере, Caddy — со своим CA вместо DNS-01) и настоящую копию шага backup прогоняет CI (`release-build`, `scripts/ci/first_install_rehearsal.sh`) на образах и бандле релиза; настоящий S3, заказ сертификата и остальное ниже — нет.
- `repo-idle` без control-pg; `stanza-create` на пустом repo1 после `repo-detach 2`; ответ `pgbackrest --repo=1 info --output=json` для отсутствующей stanza (код статуса 1) — при подключённом и при отсоединённом repo2.
- Что `metrilark migrate`, `migrate-journal`, `migrate-clickhouse` и journal-init пишут в журнал прогона: ни секретов, ни текста SQL там быть не должно.
- basebackup с hba журнала и pgpass standby; восстановление потерянного слота.
- `docker pull` под `env -i`; выпуск сертификата; выгрузка эскроу.
- Отсоединённый прогон под настоящими `setsid` и `flock` при обрыве ssh; место на диске при загрузке; бюджеты попыток readyz и web.

## Известные ограничения

- `metrilark-host` не принимает профиль `single` (crates/ops/src/host/node.rs): шаги восстановления узла — вручную.
- Ни одна строка этого runbook о поведении на сервере не подтверждена прогоном.
