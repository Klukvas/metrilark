# Один сервер: подготовка хоста и копии (день запуска)

Контракт: [stage-6/single-host.md](../../plans/stage-6/single-host.md) (пп. 5, 8, 11), поправки ревью — в плане. Здесь только то, что делают руками до первого деплоя, и как проверить каждый шаг. Деплой — [single-host-deploy.md](single-host-deploy.md). Условные обозначения: **В** — владелец, **О** — оператор.

**Что проверено и что нет.** Скрипты `infra/hosts/single-bootstrap.sh`, `single-escrow.sh` и режим `single` у `apply.sh`/`backup.sh` проверены только офлайн, на macOS, с подставными командами (`scripts/ci/tests/single_bootstrap_test.sh`): порядок шагов, отказы, правила файрвола, отсутствие секретов в выводе и в аргументах команд. Всё, что ниже помечено «не проверено на стенде», ни разу не запускалось на настоящем Debian 13.

## Что должно быть до начала

1. Сервер Hetzner Cloud (CCX33, 32 ГБ — полный размер; или сервер на 16 ГБ — размер `small`, [план](../../plans/stage-6/single-host.md) п. 16: лимиты контейнеров 13 184 MiB, вне них ≈ 2 GiB, swap бутстрап не настраивает; Debian 13), SSH-ключ владельца, Cloud Firewall только 22/80/443. Провайдерские снимки выключены. Данные на диске не шифруются (решение контракта).
2. **Отдельный локальный том для журнала** (решение D6): ФС XFS на 40 ГБ, смонтированная в `/srv/journal`. Сетевой том (Hetzner Volume) для журнала не используется: fsync обоих слотов не должен ходить по сети; бутстрап отказывает, если ФС не `xfs`, источник — NFS-подобный (`host:/path`) или `/dev/disk/by-id/scsi-0HC_Volume_*`, либо размер ФС меньше 95% от строки `LV vg0 journal … <n>G` в `host/installimage.conf` каталога. На облачном сервере без второго локального диска том делается из rescue-системы: раздел `/boot` 1 ГБ, LVM `vg0` на остальном диске, LV `journal` 40 ГБ (`xfs`, `/srv/journal`), LV `root` на остатке (`ext4`, `/`) — это содержимое `installimage.conf`, отрендеренного `python3 infra/render.py single` (без `CRYPTPASSWORD`). Перед запуском в этом файле нужно заменить две строки (на копии в rescue-системе; значения из репозитория — заглушки):
   - `IMAGE PENDING-6-01` — значение `host.installimage_image` в `infra/envs/single/values.toml`, заглушка до выбора образа. Подставить имя файла образа Debian 13 из каталога образов rescue-системы Hetzner: зайти в rescue и выполнить `ls /root/images`, взять имя файла Debian 13 (бутстрап проверяет, что система — Debian 13). Сканер заглушек этот файл не проверяет (`host/installimage.conf` исключён по имени), так что заглушка в нём не остановит ни бандл, ни деплой — но `installimage` с ней не установит ничего.
   - `DRIVE1 /dev/sda` — значение `nodes.main.disks`, одно устройство (с несколькими дисками рендер отказывает). Проверить в rescue-системе командой `lsblk -dno NAME,SIZE,TYPE`: устройство типа `disk` на нужный объём (160 ГБ у сервера на 16 ГБ, 240 ГБ у CCX33) должно называться так же; если называется иначе (например `/dev/vda`), исправить `DRIVE1` в копии. Не проверено на стенде: как именно называется диск у этих серверов.
   Остальные строки (`PART /boot ext4 1G`, `PART lvm vg0 all`, `LV vg0 journal /srv/journal xfs 40G`, `LV vg0 root / ext4 all`) менять не нужно: размер LV журнала бутстрап читает отсюда же и сверяет с реальной ФС.
   Запуск: `installimage -a -c host/installimage.conf`, перезагрузка. Не проверено на стенде: что CCX33 даёт такую разметку.
3. Отрендеренный каталог `build/infra/single/single/` (на машине оператора; для сервера на 16 ГБ — `python3 infra/render.py single --size small`, тот же размер, что в variable `HOST_SIZE`), `scripts/deploy/deploy-gate.sh`, публичные ключи: деплоя (его пара лежит в GitHub secret `DEPLOY_SSH_KEY`) и оператора.
4. Владелец создал **закрытый** ключ age офлайн и держит его вне сервера: `age-keygen -pq=false -o owner.key` (обычный X25519, `age1` + 58 символов). Постквантовый ключ (`age1pq1…`, умолчание age 1.3+) и плагинные (`age1yubikey1…`) бутстрап и эскроу отвергают: age на хосте — из Debian 13 (1.2.x, не проверено на стенде), а плагинный получатель запустил бы `age-plugin-*` из `PATH` от root. Открытая часть передаётся бутстрапу как `--escrow-recipient` и запоминается на хосте (см. ниже). Закрытая часть на хосте не появляется нигде.

**Ключ деплоя эквивалентен root на хосте.** Шлюз (правильно) запускает от root deploy-скрипт и compose из загруженного релиза, и ничто не привязывает загрузку к известному коммиту. Принудительная команда, закрытая грамматика и блокировка ограничивают случайности и неосторожное использование; решительного владельца ключа они не останавливают: он может выполнить на сервере что угодно от root. Поэтому ключ деплоя создаётся только для этой цели, хранится только как секрет окружения CI и нигде не переиспользуется. При подозрении на утечку: удалить `/etc/ssh/authorized_keys.d/metrilark-deploy`, сгенерировать новый ключ, заново запустить бутстрап с новым `--deploy-key`, просмотреть журнал релизов (что и когда загружалось и запускалось).

## Вариант: обычный KVM VPS с образом Debian 13 от провайдера

Первый боевой хост может быть обычным KVM VPS (размер `small`: 8 shared vCPU, 16 ГБ, 256 ГБ), на который провайдер сам ставит Debian 13 из своего образа. Всё ниже заменяет пп. 1–2 «Что должно быть до начала» и шаг с `installimage`; пп. 3–4 и таблица «Порядок в день запуска» остаются как есть. Решение — п. 18 [плана](../../plans/stage-6/single-host.md). Весь вариант **не проверен на стенде**: ни один шаг не запускался на настоящем VPS.

**Что пропускается.** Rescue-система и `installimage` не нужны, `IMAGE PENDING-6-01` и `DRIVE1` в копии `installimage.conf` править не нужно: на хосте значение `host.installimage_image` не читается. Сам файл `host/installimage.conf` из отрендеренного каталога `single/` по-прежнему нужен: бутстрап требует его наличия (`check_catalog`, `single-bootstrap.sh:151`) и берёт из строки `LV vg0 journal /srv/journal xfs 40G` размер тома (`journal_lv_kib`, `single-bootstrap.sh:171-177`). Рендер делается как обычно: `python3 infra/render.py single --size small`.

**1. Том журнала делается руками до бутстрапа.** Бутстрап отказывает, если `/srv/journal` не смонтирован как отдельная **локальная** ФС `xfs` размером не меньше 95% от 40G (`journal_problems`, `single-bootstrap.sh:179-198`), а `apply.sh` без этого монтирования останавливается (`apply.sh:196`). Образ провайдера этого тома не создаёт. Команды, значения в `<…>` — свои:

```
lsblk -o NAME,SIZE,TYPE,FSTYPE,MOUNTPOINTS      # какая разметка и где есть свободное место
apt-get install -y xfsprogs                      # mkfs.xfs нужен до бутстрапа; сам он ставит пакеты позже
# а) раздел из нераспределённого места диска:
parted /dev/<диск> unit GiB print free
parted -s /dev/<диск> mkpart journal xfs <начало>GiB <конец>GiB   # не меньше 40 GiB
partprobe /dev/<диск>
# б) либо отдельное блочное устройство /dev/<устройство>, если провайдер даёт второй локальный диск
mkfs.xfs -L journal /dev/<раздел-или-устройство>
blkid -s UUID -o value /dev/<раздел-или-устройство>              # UUID для fstab
mkdir -p /srv/journal
echo 'UUID=<uuid> /srv/journal xfs defaults 0 2' >> /etc/fstab   # по UUID, не по имени устройства
mount /srv/journal
findmnt /srv/journal                             # FSTYPE xfs, SOURCE — ваше устройство
df -h /srv/journal                               # размер не меньше 38 GiB (95% от 40G)
```

- **Файл-образ на корневой ФС (loop-файл) не годится.** Журнал живёт на отдельной ФС затем, чтобы ClickHouse и control plane не могли занять место под WAL журнала ([ADR-0001](../../adr/0001-durable-ingestion-log.md), строка про том журнала; тот же довод в комментарии `apply.sh:194-195`: каталоги слотов на корневой ФС «тихо теряют» эту гарантию). Loop-файл делит место и очередь ввода-вывода с корнем. Проверка бутстрапа его не отличит по тексту (`mountpoint`, `xfs`, размер) — не проверено на стенде; удерживает только дисциплина оператора.
- **Корневую ФС онлайн уменьшить нельзя.** Если свободного места нет и второго диска нет, нужен другой путь: переустановить систему из панели провайдера с собственной разметкой (если она это умеет) или взять сервер с запасом на диске.
- Проверка бутстрапа отвергает сетевой том провайдера только по имени `/dev/disk/by-id/scsi-0HC_Volume_*` (`PROVIDER_VOLUMES`, `single-bootstrap.sh:34`) и источник вида `host:/path`; сетевой блочный диск другого провайдера она не узнает. Устройство под журнал должно быть локальным диском сервера (решение D6).
- Для 256 ГБ раздел под журнал берётся из неразмеченного хвоста диска; корню остаётся остальное (бутстрап требует ≥ 10 GiB свободных на `/`).

**2. Чужие идентификаторы.** `apply.sh` создаёт группу `docker` с gid 990 (`ensure_group docker "$DOCKER_GID"`, `apply.sh:183`; значение `docker_gid` в `infra/envs/single/values.toml`), группу `metrilark-worker` с gid 65532 (`worker_gid`) и аккаунты журнала `metrilark-journal-a`/`-b` с uid и gid 2101/2102 (`apply.sh:163-173`, `slot_a_uid`/`slot_b_uid`). Если такой id уже занят другим именем, `apply.sh` падает позже, чем хочется. До бутстрапа:

```
getent group 990 65532 2101 2102
getent passwd 2101 2102
```

Обе команды должны ничего не напечатать (код 2). Любая строка — id занят образом провайдера: разобраться до бутстрапа, ids в контракте фиксированы.

**3. Память.** Предрелизная проверка деплоя требует `MemTotal` ≥ бюджет контейнеров + 2048 MiB (`MEMORY_RESERVE_MIB`, `host-deploy.sh:78`). Для `small` бюджет 13 312 MiB (`infra/sizes/small/size.toml`), значит нужно **не меньше 15 360 MiB**. До первого релиза: `grep MemTotal /proc/meminfo` (значение в kB делить на 1024). VPS «на 16 ГБ» показывает меньше 16 384 MiB; если выходит меньше 15 360, релиз откажет, и сервер нужно брать побольше.

**4. После бутстрапа вход root по SSH закрыт** (`PermitRootLogin no`, `single-bootstrap.sh:441`). Путь восстановления при потере ключа владельца — VNC/serial-консоль из панели провайдера, а не rescue-система (в «Известных ограничениях» ниже про консоль Hetzner читать так же). Не проверено на стенде: что консоль провайдера принимает вход пользователем `metrilark-ops` и что на образе есть getty на ней.

**5. Файрвол провайдера не обязателен.** Правила nftables хоста (`nftables-single.conf.tmpl`) сами пропускают только `tcp 22`, `tcp 80`, `tcp 443` и `udp 443`, остальное входящее отбрасывают (`policy drop`), плюс established/related, loopback и ICMP с лимитом 10/с. Файрвол провайдера можно добавить для глубины защиты, тогда в нём те же порты (HTTP/3 — `udp 443`). Не проверено на стенде: что правила вступают в силу до первого запуска Docker на образе провайдера.

**6. DNS и хранилища остаются где были.** Токен DNS-01 для Caddy (`dns-acme-token`, плагин `dns hetzner` в `Caddyfile.tmpl`) говорит с API зоны, а бакеты Object Storage — с S3-эндпоинтами из `[s3]` в `values.toml`: оба идут по сети и от провайдера сервера не зависят. Менять ничего не нужно; только адрес в записях DNS указывает на новый сервер. Не проверено на стенде: что исходящий доступ к ним с VPS не ограничен.

## Порядок в день запуска

| № | Кто | Шаг | Как проверить |
|---|---|---|---|
| 1 | О | Скопировать на сервер каталог `single/`, скрипты и шлюз: `scp -r build/infra/single/single root@<host>:/root/node` и `scp infra/hosts/single-bootstrap.sh scripts/deploy/deploy-gate.sh root@<host>:/root/` | `ls /root/node/host/apply.sh /root/single-bootstrap.sh /root/deploy-gate.sh` |
| 2 | О | Репетиция: `bash /root/single-bootstrap.sh --deploy-key '<pub>' --operator-key '<pub>' --node-dir /root/node --deploy-gate /root/deploy-gate.sh --escrow-recipient <age1…> --dry-run` (`--escrow-recipient` обязателен; на сухом прогоне те же проверки машины печатаются как `warn: a real run would refuse: …`) | в выводе строки `step 01 preflight` … `step 11 verify`, последняя `result: ok changed=<n> (dry run: would change)`; на сервере ничего не изменилось |
| 3 | О | То же без `--dry-run` | `result: ok changed=<n>`, код 0 |
| 4 | О | Повторить шаг 3 | `result: ok changed=0` (на подставных командах проверено; на стенде — нет) |
| 5 | О | **Не закрывая** сессию root: войти вторым окном `ssh metrilark-ops@<host>`, затем `sudo -n true` | вход по ключу проходит; `ssh root@<host>` отказывает |
| 6 | В | Записать открытый ключ хоста в GitHub variable `DEPLOY_KNOWN_HOSTS`, строка вида `<тип ключа> <ключ base64>` **без имени хоста в начале**: `ssh-keyscan -t ed25519 <host> 2>/dev/null \| cut -d' ' -f2-` (ssh-keyscan печатает `<host> ssh-ed25519 AAAA…`, и workflow такую строку отвергает: см. под таблицей) | сверить отпечаток: `ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub` на сервере и `ssh-keygen -lf <(echo '<значение переменной>')` у себя — должны совпасть |
| 7 | О | Проверка шлюза с машины CI-ключа: `ssh -i <deploy key> metrilark-deploy@<host> status` | ответ шлюза (verb `status`); шлюз отвергает ввод вне своей грамматики (это защита от ошибок, не от владельца ключа; не проверено на стенде) |

**Какую форму принимает `DEPLOY_KNOWN_HOSTS`.** Шаг «SSH to the host» в `.github/workflows/release.yml` читает переменную построчно, пустые строки пропускает, каждая остальная должна целиком подойти под `^(ssh-ed25519|ecdsa-sha2-nistp256|ecdsa-sha2-nistp384|ecdsa-sha2-nistp521|ssh-rsa) <base64>( <комментарий>)?$`; иначе красный шаг с текстом `DEPLOY_KNOWN_HOSTS lines must be '<key type> <base64 key>'`. Имя хоста в строке не нужно и не допускается: workflow сам записывает каждый ключ под фиксированным псевдонимом `metrilark-deploy-target`, а адрес берёт из `DEPLOY_HOST`. Строки `# <host>:22 SSH-2.0-…`, которые ssh-keyscan печатает как комментарии, тоже отвергаются — поэтому `2>/dev/null` и `cut`. Значение с самого сервера: `cut -d' ' -f1,2 /etc/ssh/ssh_host_ed25519_key.pub` (файл содержит тип, ключ и комментарий; комментарий допустим, но не нужен). Пустая переменная или только пустые строки — отказ `Environment production lacks the variable DEPLOY_KNOWN_HOSTS`.

**Один ключ на всё (`--shared-key`).** По умолчанию бутстрап отказывает, если ключ деплоя и ключ оператора совпадают (сравниваются данные ключа, комментарий и пробелы по краям не в счёт): ключ CI не должен быть ещё и входом в аккаунт с sudo без пароля. Владелец хоста на одного человека может выбрать один ed25519-ключ для всего: добавить `--shared-key` к `single-bootstrap.sh` (и к репетиции `--dry-run`) и передать один и тот же ключ в `--deploy-key` и `--operator-key`. Опция без значения; с разными ключами бутстрап отказывает, без опции с одинаковыми отказывает, как раньше. Больше ничего она не меняет: у `metrilark-deploy` остаётся ограниченный ключ с forced command в `/etc/ssh/authorized_keys.d/`, у `metrilark-ops` свой `authorized_keys`, проверки sshd те же; бутстрап печатает строку `warn: --shared-key: …`. Цена: тот, у кого есть секрет CI (`DEPLOY_SSH_KEY`), получает неограниченный вход с sudo; при двух ключах утёкший секрет CI доходит до хоста только через шлюз деплоя. Вернуться к двум ключам: перезапустить бутстрап **без** `--shared-key` и с новым ключом оператора в `--operator-key` (новый ключ деплоя в `--deploy-key`, если менялся и он). Повторный запуск переписывает `authorized_keys` оператора и файл ключа деплоя, если содержимое отличается (на подставных командах проверено: `single_bootstrap_test.sh`); не проверено на стенде: что уже открытые сессии со старым ключом при этом не закрываются, их закрывает оператор (`pkill -u metrilark-ops` или перезагрузка), и что старый ключ нигде больше не лежит (например, в `~/.ssh` оператора на его машине и в секрете CI).

Что делает `single-bootstrap.sh` (каждый шаг печатает `step NN <имя>: …`):
`preflight` — отказывает, если есть файл тестовой машины (проверка `apply.sh`, не обходится), если правила файрвола открывают что-то кроме 22/80/443, если ключи не читает `ssh-keygen` (ключ деплоя — только ed25519; ключ оператора — ed25519, ecdsa или RSA от 3072 бит; один и тот же ключ в обоих местах отвергается, если не задан `--shared-key`, см. выше), если `--escrow-recipient` не обычный ключ age, если `/srv/journal` не точка монтирования, не `xfs`, сетевая ФС, том провайдера (в том числе LVM поверх него, по `lsblk -lsno PATH`) или меньше 95% размера из `installimage.conf`, если это не Debian 13, если свободно меньше 10 ГиБ;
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
