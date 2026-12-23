# Один сервер: подготовка хоста и копии (день запуска)

Контракт: [stage-6/single-host.md](../../plans/stage-6/single-host.md) (пп. 5, 8, 11), поправки ревью — в плане. Здесь только то, что делают руками до первого деплоя, и как проверить каждый шаг. Деплой — [single-host-deploy.md](single-host-deploy.md). Условные обозначения: **В** — владелец, **О** — оператор.

**Что проверено и что нет.** Скрипты `infra/hosts/single-bootstrap.sh`, `single-escrow.sh` и режим `single` у `apply.sh`/`backup.sh` проверены только офлайн, на macOS, с подставными командами (`scripts/ci/tests/single_bootstrap_test.sh`): порядок шагов, отказы, правила файрвола, отсутствие секретов в выводе и в аргументах команд. Всё, что ниже помечено «не проверено на стенде», ни разу не запускалось на настоящем Debian 13.

## Что должно быть до начала

1. Сервер Hetzner Cloud (CCX33, 32 ГБ — полный размер; или сервер на 16 ГБ — размер `small`, [план](../../plans/stage-6/single-host.md) п. 16: лимиты контейнеров 13 184 MiB, вне них ≈ 2 GiB, swap бутстрап не настраивает; Debian 13), SSH-ключ владельца, Cloud Firewall только 22/80/443. Провайдерские снимки выключены. Данные на диске не шифруются (решение контракта).
2. **Отдельный локальный том для журнала** (решение D6): ФС XFS на 40 ГБ, смонтированная в `/srv/journal`. Сетевой том (Hetzner Volume) для журнала не используется: fsync обоих слотов не должен ходить по сети; бутстрап отказывает, если ФС не `xfs`, источник — NFS-подобный (`host:/path`) или `/dev/disk/by-id/scsi-0HC_Volume_*`, либо размер ФС меньше 95% от строки `LV vg0 journal … <n>G` в `host/installimage.conf` каталога. На облачном сервере без второго локального диска том делается из rescue-системы: раздел `/boot` 1 ГБ, LVM `vg0` на остальном диске, LV `journal` 40 ГБ (`xfs`, `/srv/journal`), LV `root` на остатке (`ext4`, `/`) — это содержимое `installimage.conf`, отрендеренного `python3 infra/render.py single` (без `CRYPTPASSWORD`). Запуск: `installimage -a -c host/installimage.conf`, перезагрузка. Не проверено на стенде: что CCX33 даёт такую разметку.
3. Отрендеренный каталог `build/infra/single/single/` (на машине оператора; для сервера на 16 ГБ — `python3 infra/render.py single --size small`, тот же размер, что в variable `HOST_SIZE`), `scripts/deploy/deploy-gate.sh`, публичные ключи: деплоя (его пара лежит в GitHub secret `DEPLOY_SSH_KEY`) и оператора.
4. Владелец создал **закрытый** ключ age офлайн и держит его вне сервера: `age-keygen -pq=false -o owner.key` (обычный X25519, `age1` + 58 символов). Постквантовый ключ (`age1pq1…`, умолчание age 1.3+) и плагинные (`age1yubikey1…`) бутстрап и эскроу отвергают: age на хосте — из Debian 13 (1.2.x, не проверено на стенде), а плагинный получатель запустил бы `age-plugin-*` из `PATH` от root. Открытая часть передаётся бутстрапу как `--escrow-recipient` и запоминается на хосте (см. ниже). Закрытая часть на хосте не появляется нигде.

**Ключ деплоя эквивалентен root на хосте.** Шлюз (правильно) запускает от root deploy-скрипт и compose из загруженного релиза, и ничто не привязывает загрузку к известному коммиту. Принудительная команда, закрытая грамматика и блокировка ограничивают случайности и неосторожное использование; решительного владельца ключа они не останавливают: он может выполнить на сервере что угодно от root. Поэтому ключ деплоя создаётся только для этой цели, хранится только как секрет окружения CI и нигде не переиспользуется. При подозрении на утечку: удалить `/etc/ssh/authorized_keys.d/metrilark-deploy`, сгенерировать новый ключ, заново запустить бутстрап с новым `--deploy-key`, просмотреть журнал релизов (что и когда загружалось и запускалось).

## Порядок в день запуска

| № | Кто | Шаг | Как проверить |
|---|---|---|---|
| 1 | О | Скопировать на сервер каталог `single/`, скрипты и шлюз: `scp -r build/infra/single/single root@<host>:/root/node` и `scp infra/hosts/single-bootstrap.sh scripts/deploy/deploy-gate.sh root@<host>:/root/` | `ls /root/node/host/apply.sh /root/single-bootstrap.sh /root/deploy-gate.sh` |
| 2 | О | Репетиция: `bash /root/single-bootstrap.sh --deploy-key '<pub>' --operator-key '<pub>' --node-dir /root/node --deploy-gate /root/deploy-gate.sh --escrow-recipient <age1…> --dry-run` (`--escrow-recipient` обязателен; на сухом прогоне те же проверки машины печатаются как `warn: a real run would refuse: …`) | в выводе строки `step 01 preflight` … `step 11 verify`, последняя `result: ok changed=<n> (dry run: would change)`; на сервере ничего не изменилось |
| 3 | О | То же без `--dry-run` | `result: ok changed=<n>`, код 0 |
| 4 | О | Повторить шаг 3 | `result: ok changed=0` (на подставных командах проверено; на стенде — нет) |
| 5 | О | **Не закрывая** сессию root: войти вторым окном `ssh metrilark-ops@<host>`, затем `sudo -n true` | вход по ключу проходит; `ssh root@<host>` отказывает |
| 6 | В | Записать отпечаток host key: `ssh-keyscan -t ed25519 <host>` → GitHub variable `DEPLOY_KNOWN_HOSTS` | сверить с `ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub` на сервере |
| 7 | О | Проверка шлюза с машины CI-ключа: `ssh -i <deploy key> metrilark-deploy@<host> status` | ответ шлюза (verb `status`); шлюз отвергает ввод вне своей грамматики (это защита от ошибок, не от владельца ключа; не проверено на стенде) |

Что делает `single-bootstrap.sh` (каждый шаг печатает `step NN <имя>: …`):
`preflight` — отказывает, если есть файл тестовой машины (проверка `apply.sh`, не обходится), если правила файрвола открывают что-то кроме 22/80/443, если ключи не читает `ssh-keygen` (ключ деплоя — только ed25519; ключ оператора — ed25519, ecdsa или RSA от 3072 бит; один и тот же ключ в обоих местах отвергается), если `--escrow-recipient` не обычный ключ age, если `/srv/journal` не точка монтирования, не `xfs`, сетевая ФС, том провайдера (в том числе LVM поверх него, по `lsblk -lsno PATH`) или меньше 95% размера из `installimage.conf`, если это не Debian 13, если свободно меньше 10 ГиБ;
`packages` — `age zstd curl chrony nftables unattended-upgrades sudo …`;
`time` — chrony; `accounts` — `metrilark-deploy` (shell `/bin/sh`, без пароля, ключ с `restrict,command="sudo -n /usr/local/sbin/metrilark-deploy-gate"` лежит в `/etc/ssh/authorized_keys.d/metrilark-deploy` (root:root 0644, вне домашнего каталога; sshd читает его через `Match User metrilark-deploy` в `05-metrilark-single.conf`)) и `metrilark-ops` (ключ владельца, sudo без пароля — у аккаунта нет пароля);
`deploy-gate` — `/usr/local/sbin/metrilark-deploy-gate` и `/etc/sudoers.d/metrilark-deploy` (только этот путь и только без аргументов — `… metrilark-deploy-gate ""`; запрос приходит в `SSH_ORIGINAL_COMMAND` (`env_keep`), аргументов у шлюза нет; проверяется `visudo -cf`);
`directories` — `/etc/metrilark/{secrets 0700,store 0700,pgbackrest}`, `/var/lib/metrilark/{releases,state 0700,backups 0700,textfile}`, `/usr/local/lib/metrilark/bin`; `/etc/metrilark/compose-profiles` ровно `single`; `/etc/metrilark/escrow-recipient` (root:root 0644) — открытый ключ владельца для эскроу, его меняет только повторный запуск бутстрапа;
`apply` — `host/apply.sh` каталога: аккаунты слотов журнала, Docker Engine нужных версий с `json-file` 50m × 5, каталоги данных и владельцы секретов, конфиг pgBackRest (полный, с `repo2`), nftables из `nftables-single.conf` (без `include` и каталога `nftables.d`), unit'ы (без status-page и Tang); таймеры копий остаются выключенными до первого деплоя;
`firewall` — сверка загруженного набора правил: открыто только 22/tcp, 80/tcp, 443/tcp, 443/udp и ICMP. Проверка строгая: в цепочке `input` (`policy drop`) допустимы только правила established/related, invalid drop, loopback, ICMP и `tcp|udp dport <числа>`; правило без порта (`iifname … accept`, `ip saddr … accept`, `meta l4proto tcp accept`), `include`, наборы, `jump`/`goto` отвергаются. Цепочка `forward` тоже по списку: `ct state established,related accept`; `iif(name) "docker0"|"br-…" accept`; `ct status dnat meta l4proto tcp|udp ct original proto-dst <порт|{ порты }> accept` (только 80 и 443: DNAT на порт 22 контейнера не пройдёт); цепочка обязана быть `policy drop` (последняя строка `ct status dnat drop` допустима, но не заменяет политику: трафик на адрес контейнера без DNAT иначе прошёл бы). Загруженный набор читается в обеих формах (имена и числа: `{ 1, 58 }`, `6`/`17`; на настоящем nft не проверено). Нужна ровно одна цепочка `forward`: порты Docker проходят через `forward`, не `input`, поэтому она должна быть `policy drop` либо заканчиваться правилом `ct status dnat drop`;
`upgrades` — автообновления только Debian Security, `Automatic-Reboot "false"` (перезагрузка вручную после обновления ядра);
`ssh` — `PermitRootLogin no`, `PasswordAuthentication no`, ключ деплоя из `authorized_keys.d` для `metrilark-deploy`; отказывается, если у `metrilark-ops` нет ключа; после установки выполняются полный `sshd -t` и `sshd -T -C user=…` (ключ деплоя читается из `authorized_keys.d` для `metrilark-deploy` и не для root); при отказе возвращается предыдущая версия файла (при первом запуске — файл удаляется);
`verify` — логирование Docker, chrony, nftables, sudo-правило шлюза.

Чего скрипт не делает: не создаёт файлы тестовой машины, не открывает порты баз и операторов (по контракту они только на `127.0.0.1`; не проверено на стенде), не включает swap (контракт его не требует), не печатает и не читает секретов.

## Секреты и эскроу

Пароли и ключи между контейнерами генерирует сам хост (`host_secrets.py`, деплой), в GitHub их нет. Копия сгенерированного файла — `host/single-escrow.sh <generated.env>`: age на открытый ключ владельца (тот, что закреплён бутстрапом в `/etc/metrilark/escrow-recipient`), загрузка в `<prefix>-pg/escrow/generated-<UTC>.env.age`. Скрипт fail-closed: нет закреплённого ключа (`no pinned recipient`), ключ в `issued.env` или `--recipient-file` отличается от закреплённого, нет логина S3, файл читаем остальным, не загрузилось или бакет показал другой размер — код ≠ 0 и деплой останавливается до шага `data`. Без эскроу потеря диска теряет шифр pgBackRest и все пароли.

Откуда он берёт данные: открытый ключ — только закреплённый (деплой-канал не может подменить получателя: `clickhouse-backup-age-recipient` или `OWNER_RECOVERY_AGE_RECIPIENT` в `/etc/metrilark/store/issued.env` обязаны с ним совпасть). Смена ключа владельца = повторный запуск бутстрапа с новым `--escrow-recipient`, затем эскроу пишется заново (хэш учитывает и файл, и ключ); закрепление останавливает подмену данными (`issued.env`), но не скомпрометированный деплой-канал: он поставляет сам скрипт эскроу и работает от root. Ротация: повторить бутстрап с новым `--escrow-recipient` и в том же изменении обновить `OWNER_RECOVERY_AGE_RECIPIENT` и `clickhouse-backup-age-recipient`; пока они расходятся, эскроу отказывает и деплой останавливается, когда совпали — следующий деплой пишет эскроу заново; логин S3 — `s3-backup-access-key-id`, `s3-backup-secret-key` там же; бакет и endpoint — `host/backup.env` релиза. Логин передаётся curl через конфигурацию на stdin: его нет ни в аргументах, ни в файлах.

**Проверка дня 1 (В):** скачать последний файл `escrow/generated-*.env.age` на свою машину и расшифровать закрытым ключом: `age -d -i <private.key> generated-<UTC>.env.age | wc -l` — число строк больше нуля (значения не открывать и никуда не копировать). Пока это не сделано один раз, эскроу не считается рабочим.

## Копии (контракт п. 11)

Таймеры ставит `apply.sh` при первом деплое: `metrilark-backup-pg` (04:30 UTC, полная в воскресенье, иначе diff), `metrilark-backup-ch` (03:30 UTC), `metrilark-backup-metrics` (каждые 5 мин). Журнал не копируется (его standby на том же диске).

Минимальная проверка восстановимости в день 1, после первого деплоя:
1. О: `sudo /opt/metrilark/host/backup.sh pg` и `… ch` вручную по разу. Код 0.
2. О: `sudo /opt/metrilark/host/backup.sh info` — есть полная копия и архив WAL; `sudo /opt/metrilark/host/backup.sh check` проходит (флаг `--no-archive-check` не используется нигде).
3. О: `sudo /opt/metrilark/host/backup.sh status` — для `pg` и `ch` есть `last-success-epoch`, записи `pending-done-records` растут (`.done.json` не пишется автоматически, R-19; рестор-инструменты такие копии сами не берут).
4. В: скачать последний объект `<prefix>-ch` и прочитать офлайн-ключом: `age -d -i <private.key> <файл> | tar -t | head`.

Не утверждать: что восстановление проверено. Не сделано: restore-drill, PITR на чистом хосте, repo2, Object Lock, `.done.json`.

## Известные ограничения

- Профиль `compose-profiles = single` отвергает `metrilark-host` (crates/ops/src/host/node.rs:137-138): его операции (promote, rejoin) на этом хосте недоступны. Решение D7.
- Таймеры копий не включаются до первого деплоя: если деплой не доходил до `apply`, копий нет.
- Бутстрап закрывает вход root по SSH: потеря ключа владельца = консоль Hetzner (rescue).

## Не проверено на стенде

Всё из таблицы шагов на настоящем сервере; повторный запуск с `changed=0`; `sshd -t`/`reload` и применение `05-metrilark-single.conf` (учёт `Include` и `Match` в Debian 13); `unattended-upgrade --dry-run -v` показывает только `-security`; сигнатура SigV4 для PUT/HEAD через `curl --aws-sigv4` против Hetzner Object Storage; поведение `pgbackrest_repo.sh reapply` на первом запуске без контейнера; что `/srv/journal` на CCX33 существует как отдельный локальный том и что `findmnt` показывает там `xfs`; что `Match User` в drop-in не задевает остальные `Match`-блоки Debian 13 (он последний в файле); что в Debian 13 age 1.2.x и принимает ключ `age-keygen -pq=false`; `host_check.sh` в режиме single (нужен Docker и рендер `single` в `/r/single/single`).
