# Отсечение прежнего писателя и возврат узла резервной копией

## Признаки

Нужно повысить выжившую реплику, заменить неисправный узел или пересоздать standby после потери подтверждения удаления ключей. Старый том может загрузиться независимо и принять запись.

## Проверить

1. Сверить физические идентификаторы обеих машин, слоты a/b, активную запись журнала, dataset, activation, epoch, assignment, incarnation и операцию последней активации. Установить, на каком диске находятся единственные сохранившиеся данные. При сомнении остановиться до любого стирания.
2. Проверить единственный хост оператора, его идентификатор, каталог состояния, блокировку, снимок незавершённой операции и метки провайдера. Отсутствующий файл меток или чужой идентификатор не означают, что узел свободен. Не переносить процедуру на второй хост.
3. Нужны подтверждённый операторский канал с ограниченной командой, проверка ключа узла, работающие адаптеры провайдера и локальных шагов, проверенная процедура аппаратного восстановления и отдельное разрешение на разрушительные действия. Актуальный [CLI rejoin](../../../crates/cli/src/rejoin.rs) после проверки аргументов в развёрнутом окружении отказывает с `rejoin_adapter_unproven`, а в development или test проверяет настройки узлов, ключи и провайдера (коды ниже) и останавливается не дальше `rejoin_basebackup_unavailable`; `failover run` с узлами — не дальше `journal_handoff_adapter_missing`. **До допуска реального адаптера остановиться**.
   Настройки оператора (`failover run` и `rejoin`): `METRILARK__NODES__STATE_DIR` (абсолютный путь без пробелов, `~`, `%`, `$`; в нём `operator-node-key` с правами 0600 и `known_hosts/<slot>-<incarnation>`), `METRILARK__NODES__SLOT_A__ADDRESS`, `METRILARK__NODES__SLOT_A__INCARNATION`, то же для `SLOT_B`; все пять ключей или ни одного (иначе `nodes_configuration_invalid`). Без секции `rejoin` отказывает `rejoin_nodes_unconfigured`, `failover run` — `failover_hosts_adapter_missing`. Ключ оператора или закреплённый ключ узла не в порядке — `node_identity_unsafe` / `node_host_key_unpinned` до запуска ssh. `METRILARK__FENCING__PROVIDER` принимает только `dry-run` (иначе `fencing_provider_invalid`); он ничего не отсекает и разрешён только в сборке с `fake-providers` при `METRILARK__ENV` development или test, иначе `fencing_provider_unavailable`; каждая строка вывода тогда содержит `provider=dry-run`. Без провайдера `failover run` останавливается на `failover_provider_adapter_missing`. Пока на узле нет LOGIN репликатора (R-14), `rejoin` после всех проверок останавливается на `rejoin_basebackup_unavailable` до отсечения и очистки; `failover run` с узлами и dry-run останавливается до первого шага на `journal_handoff_adapter_missing`. Коды этих двух команд и что делать: `node_environment_unset` — задать `METRILARK__ENV`; `node_environment_mismatch` — окружение оператора не совпало с окружением узлов, исправить настройку, не обходить; `node_adapter_unproven` — канал к узлам вне development и test не допущен, остановиться; `node_state_dir_invalid` — указать абсолютный путь каталога состояния без запрещённых символов; `node_environment_undeclared` — dry-run не нашёл на ОБОИХ узлах собственного объявления development или test (сейчас ни один шаг узла его не сообщает, поэтому dry-run по ssh всегда останавливается здесь), ничего не отправлено, остановиться; `dry_run_state_unwritable`, `dry_run_state_unreadable` или `dry_run_state_corrupt` — каталог `dry-run-provider` в каталоге состояния недоступен или испорчен (владелец, права 0700), исправить и повторить ту же операцию; `failover_candidate_unknown` — в `Meta` журнала нет назначенной цели или её узел не держит запись `eligible`/`consuming` этой операции, сверить журнал и запись, ничего не повышать; `candidate_not_designated` — кандидат не назначенная цель журнала, остановиться и сверить `Meta`; `already_promoted` — кандидат уже не реплика, а квитанции этой операции нет, ничего не повторять, разбирать вручную; `promotion_receipt_conflict` — квитанция `promotions/<операция>.json` уже записана с другим содержимым, остановиться, не удалять файл. Не воспроизводить шаги вручную через shell на узле. На машине оператора нужен клиент OpenSSH по пути `/usr/bin/ssh`: шаги отсечения и восстановления запускают его по этому абсолютному пути, никогда через `PATH`.

### Требования к узлу

Их ставит `host/apply.sh` при каждом релизе (кроме `pg_wal` журнала); руками на узле ничего из этого не создаётся.

- `pg_wal` журнала — обычный каталог внутри PGDATA слота. Отдельный каталог WAL через символическую ссылку не поддерживается: `cluster-status` на таком узле отказывает (`pgdata_untrusted`).
- Бинарь `/usr/local/lib/metrilark/bin/metrilark-host` (root, 0755) идёт в релизе вместе с актёрами слотов.
- Ключ оператора для узлов лежит только в `/etc/ssh/metrilark/authorized_keys.root` (root, 0644, каталог 0755), одна строка `restrict,command="/usr/local/lib/metrilark/bin/metrilark-host --ssh",from="<адрес оператора>/32" ssh-ed25519 <ключ>`. Файл читает `AuthorizedKeysFile` из `/etc/ssh/sshd_config.d/10-metrilark.conf`; админский ключ остаётся в `/root/.ssh/authorized_keys`, ключ оператора там быть не должен: `apply.sh` отказывается ставить файл, если нашёл его там. Публичная половина и адрес оператора берутся из `values.toml` (`host.node_step_public_key`, `host.operator_ssh_from`, действие владельца R-21); пока в ключе `PENDING-6-01`, файл не ставится и операторский канал закрыт.
- `restrict` не отменяет `AcceptEnv`: стандартная настройка Debian (`AcceptEnv LANG LC_*`) позволяет клиенту передать эти переменные в `metrilark-host`. Узловая программа запускает каждую команду Compose и Docker с очищенным окружением (`env_clear`: только фиксированный `PATH`, `HOME=/root`, локальный сокет Docker и имя проекта) и сама передаёт `LC_ALL=C` инструментам PostgreSQL.
- Каталоги `/etc/metrilark`, `/var/lib/metrilark-host` и `/var/lib/metrilark-host/slot_a`, `slot_b` принадлежат root, без записи для группы и остальных. `/etc/metrilark/compose-profiles` (`journal-a` или `journal-b`) записывает установщик (6-01), бинарь без него отказывает с `node_slot_unknown`.
- Файлов `/etc/metrilark/node-environment`, `recovery.json` и `recovery-compare.json` на развёрнутом узле нет: они разрешают шаги восстановления и бывают только на тестовых машинах. `apply.sh` первым действием отказывается работать, если находит любой из них; удалить файл и повторить.

## Действия

### Отсечение перед повышением

1. В рамках [переключения](promote-control-plane-journal.md) закрыть Tang на выжившем узле для адреса старого primary, порт 443 прежнего primary в firewall провайдера, удалить его постоянный WireGuard peer и A-запись `ingest.`. Если Robot доступен, выключить старую машину. Состояние питания не заменяет четырёх независимых проверок.
2. Перечитать каждое состояние со стороны провайдера, DNS и выжившего узла. Связать квитанцию с операцией, прежним писателем и слотом. Ответ на отправку команды без обратной проверки недостаточен.
3. До физического повышения убедиться в устойчивом переходе кандидата `eligible → consuming`, совпадении fence, остановке приложений, закрытии пулов и отсутствии оставшихся SQL writers. Проверить достаточный бюджет памяти реплики журнала, назначение и отсутствие чужих процессов. Зафиксировать исходное состояние.
4. Повышение выполняет локальный actor. После выхода из recovery нужны квитанция, актуальный снимок каталога, горизонт и сохранившиеся записи, включая поступившие между двумя снимками. При превышении предела полного засева остановиться до reserve. Только затем допустимы reserve, подтверждённая запись позиции в control plane, зеркала и история с обратным чтением, publish и отдельный допуск после сверки.
5. Если reserve отвечает `SQL writers are not closed` / `cas_refused`, результат CLOSED. Если процесс остановился между `pg_ctl promote` и сохранением квитанции и получил `already_promoted`, результат также CLOSED. Не подделывать квитанцию, не повышать повторно и не сбрасывать запись consuming.

### Возврат резервного узла

Интерфейс после допуска — `metrilark rejoin --slot <a|b> --operation <uuid> --assignment <uuid>`. Использовать неактивный слот и отдельные новые идентификаторы операции возврата и назначения. При повторе сохранять **те же** значения и снимок.

1. Сверить ограждение с текущим активным writer, затем отправить узлу `stop-writers` с операцией возврата (узел сам проверяет, что приложения и guard слота остановлены), и только после этого прежнюю запись перевести в retired и сохранить снимок **до очистки тома**. `stop-writers` отправляется только узлу возвращаемого слота и при каждом запуске, в том числе когда запись уже retired после прерванного прогона. Успехом считается только ответ узла `done` с этим шагом, слотом и операцией; любой другой ответ — CLOSED `writer_step_unconfirmed`. Старое назначение утрачено навсегда. При `slot_is_active`, `old_record_missing` или `rejoin_snapshot_disagrees` остановиться. Отказы узла CLOSED и не повторяются автоматически: `writers_not_closed_by_operation` — шаг остановки этой операции не выполнялся; `host_lock_absent` — слот на узле не инициализирован (`journal-init` не выполнялся); `host_lock_not_a_file`, `slot_not_on_this_node`, `node_slot_unknown`, `host_state_dir_untrusted` — сеанс узла отказал до начала работы (не тот узел или не доверенное состояние), сверить адрес и слот узла; прочий отказ сеанса — `rejoin_session_refused`. RETRY: `writers_still_running` и `slot_change_busy` — повторить ту же команду (она снова остановит приложения); если `writers_still_running` возвращается, найти, что их запускает. После устранения повторить ту же команду с теми же значениями. CLI печатает только код, без класса: класс и действие — в таблице [кодов возврата](#коды-возврата) ниже.
   Разовый шаг узла, ответивший `node_step_refused` или `ssh_connection_unproven`, — CLOSED: по журналу узла и по самому результату шага вручную проверить, что шаг сделал, и только потом повторить ту же команду.
2. Подтвердить разрешение на очистку конкретного слота и соответствие фактического диска. В канале восстановления разрешить только нужный доступ. После очистки открыть временный peer с доступом только к репликации. Снять новый `pg_basebackup` от последнего активного писателя **после** его активации. Старый snapshot и `pg_rewind` не подходят.
3. Проверить новую incarnation, подтверждение происхождения копии, маркер WAL и назначение. Сохранить кандидата, зарегистрировать его, перечитать запись на обоих узлах и убедиться в состоянии eligible. При обрыве сеанса с блокировкой узла сначала сверить устойчивый снимок и состояние регистрации.
4. Только после регистрации вернуть Tang и постоянный peer с проверенным новым ключом, перечитать состояния и снять метки данной операции. Входящий 443 и DNS остаются закрытыми до отдельного решения. Удаление снимка завершает успешное восстановление доступа.
5. Проверить replay и [возврат в синхронный режим](journal-allow-degraded.md) под управлением guard. Проверить [раунды readback](native-actor-readback.md) нового назначения и отсутствие второго писателя.

#### Коды возврата

Составлено по `crates/ops/src/fencing/node.rs` (`answer`, `pinned`, `NodeStop`), `record_session.rs` (`ended`, `refused`, списки до `ready`) и `fencing/mod.rs` (`From<AllocatorError>`). RETRY — повторить ту же команду с теми же значениями; CLOSED — не повторять, пока человек не выяснил причину.

| Код | Где | Класс | Что делать |
|---|---|---|---|
| `node_step_timeout` | остановка | RETRY | повторить |
| `ssh_killed` | остановка | RETRY | ssh убит на машине оператора; повторить |
| `ssh_unavailable` | остановка, сеанс | RETRY | ssh не запустился или потерян вывод; проверить `/usr/bin/ssh`, повторить |
| `node_unreachable` | остановка, сеанс | RETRY | узел не отвечает на соединение; повторить, когда доступен |
| `node_step_retry` | остановка, сеанс | RETRY | узел ответил «повторить» (75) без кода из списка; повторить |
| `rejoin_session_unavailable` | сеанс | RETRY | сеанс закончился до `ready` без статуса выхода, убит сигналом или молчит 60 с; повторить |
| `host_record_busy` | сеанс | RETRY | запись слота занята другим сеансом; повторить позже |
| `host_record_io` | сеанс до `ready` | RETRY | ошибка ввода-вывода записи на узле; повторить |
| `host_record_unavailable` | чтение/замена записи | RETRY | то же (`host_record_busy`/`host_record_io` в сеансе); повторить |
| `rejoin_marker_busy` | сеанс | RETRY | маркер сеанса занят; повторить |
| `slot_change_busy` | сеанс, замена записи | RETRY | идёт смена слота (очистка); повторить |
| `writers_still_running` | замена записи | RETRY | приложения или guard слота снова работают; повторить, при повторении найти, что их запускает |
| `writer_step_unconfirmed` | остановка | CLOSED | нет done-строки узла для `stop-writers`, этого слота и операции; проверить, какой узел ответил (адрес и слот) |
| `node_answer_unreadable` | остановка | CLOSED | ответ узла не одна строка или не читается; проверить журнал узла |
| `node_step_refused` | остановка | CLOSED | узел отказал; по журналу узла и результату шага проверить, что сделано, затем повторить |
| `ssh_connection_unproven` | остановка, сеанс | CLOSED | ssh 255 без признака недоступности (авторизация, конфигурация, шаг убит на узле); проверить вручную, затем повторить |
| `node_host_key_changed` | остановка, сеанс | CLOSED | ключ узла не закреплённый; узел переустановлен или чужая машина — эскалировать |
| `node_identity_unsafe` | остановка, сеанс | CLOSED | ключ оператора `operator-node-key` отсутствует, не файл, не 0600 или чужой |
| `node_host_key_unpinned` | остановка, сеанс | CLOSED | нет закреплённого `known_hosts/<slot>-<incarnation>` или он небезопасен |
| `rejoin_session_refused` | сеанс | CLOSED | сеанс отказал до `ready` с кодом не из списка, другим выходом или ответил не `ready` |
| `host_lock_absent` | сеанс, замена записи | CLOSED | слот на узле не инициализирован (`journal-init`) |
| `host_lock_not_a_file` | сеанс | CLOSED | `host.lock` не обычный файл; проверить каталог слота |
| `slot_not_on_this_node` | сеанс; остановка (в журнале узла, оператору — `node_step_refused`) | CLOSED | адрес указывает на узел другого слота; `stop-writers`/`close-services` с `--slot` отказывают до остановки чего-либо; сверить адреса узлов |
| `step_slot_missing` | остановка (в журнале узла, оператору — `node_step_refused`) | CLOSED | старый оператор прислал `stop-writers`/`close-services` без `--slot`; ничего не остановлено; обновить CLI оператора |
| `node_slot_unknown` | сеанс | CLOSED | узел не знает свой слот (профиль недоверенный или нечитаемый) |
| `host_state_dir_untrusted` | сеанс | CLOSED | каталог состояния узла недоверенный |
| `writers_not_closed_by_operation` | замена записи | CLOSED | нет `rejoin.closed` этой операции |
| `host_record_session_lost`, `host_record_session_lost_after_write` | чтение/замена записи | CLOSED | сеанс оборвался (после отправленной замены — запись могла измениться); сверить запись и снимок |
| `rejoin_session_unreadable` | чтение/замена записи | CLOSED | нарушен порядок ответов сеанса |
| `host_record_corrupt`, `host_record_of_another_slot`, `active_record_kept`, `host_record_transition_refused`, `rejoin_marker_unwritable`, `host_record_refused` | чтение/замена записи | CLOSED | узел отказал в переходе записи; проверить запись слота на узле |
| `journal_not_running` | promote; журнал узла; оператору — `node_step_retry` | RETRY | журнал слота на кандидате не запущен; проверить сервис `journal-pg-<a|b>`, повторить ту же команду |
| `journal_not_promoted` | promote; журнал узла; оператору — `node_step_retry` | RETRY | `pg_ctl promote -w` вернулся, а control file журнала ещё говорит о восстановлении; повторить ту же команду (повтор сначала читает состояние и не повышает второй раз) |
| `control_plane_not_running` | promote; журнал узла; оператору — `node_step_retry` | RETRY | журнал уже повышен, `control-pg` не запущен; см. [ниже](#журнал-повышен-control-pg-не-повышается) |
| `control_plane_not_promoted` | promote; журнал узла; оператору — `node_step_retry` | RETRY | журнал уже повышен, control file `control-pg` после `pg_ctl promote -w` всё ещё говорит о восстановлении; см. [ниже](#журнал-повышен-control-pg-не-повышается) |
| `control_file_unreadable` | promote, cluster-status; журнал узла; оператору — `node_step_retry` | RETRY | вывод `pg_controldata` или файл истории timeline не читается (в том числе состояние «in crash recovery»); проверить сервис и его журнал, повторить |
| `node_not_consuming_for_operation` | promote; журнал узла; оператору — `node_step_refused` | CLOSED | запись слота на кандидате не `consuming` этой операции (нет записи, eligible, active, retired или чужая операция); ничего не запущено; сверить запись слота и операцию. Повтор после активации записи тоже даёт этот код |
| `pgdata_untrusted` | cluster-status; журнал узла; оператору — `node_step_refused` | CLOSED | PGDATA, `pg_wal` или файл истории — не обычный каталог/файл учётной записи слота (ссылка, другой владелец, другое устройство); проверить каталог слота |
| `pgdata_unreadable` | cluster-status; журнал узла; оператору — `node_step_retry` | RETRY | ошибка ввода-вывода при открытии PGDATA; повторить |
| `wipe_incomplete` | wipe-slot; журнал узла; оператору — `node_step_retry` | RETRY | очистка не закончена (ошибка ввода-вывода или исчерпан бюджет шага); `host.record` удаляется последним и остаётся; повторить ту же команду |
| `host_record_unencodable` | host-record; журнал узла; оператору — `node_step_refused` | CLOSED | сбой программы узла (выход 70) при выводе записи; проверить журнал узла |
| `cluster_answer_unwritable` | cluster-status; журнал узла; оператору — `node_step_refused` | CLOSED | сбой программы узла (выход 70) при выводе ответа; проверить журнал узла |
| `compose_failed` | любой шаг со службами; журнал узла; оператору — `node_step_retry` | RETRY | вызов Compose (в том числе `pg_controldata` или `pg_ctl promote -w` внутри контейнера) вернул ненулевой код; по журналу узла и `compose.sh logs <сервис>` найти причину, повторить ту же команду |
| `compose_timeout` | любой шаг со службами; журнал узла; оператору — `node_step_retry` | RETRY | исчерпан бюджет шага на вызовы Compose; группа процессов убита; проверить Docker на узле, повторить |
| `compose_states_unreadable` | шаги со службами; журнал узла; оператору — `node_step_retry` | RETRY | список состояний `compose ps` не разобран; повторить, при повторении проверить версию Compose |
| `compose_unavailable`, `compose_unwaitable`, `compose_answer_unreadable` | шаги со службами; журнал узла; оператору — `node_step_refused` | CLOSED | обёртка `/opt/metrilark/host/compose.sh` не запустилась, её ожидание сорвалось или ответ не UTF-8 (выход 70); проверить обёртку и Docker на узле, затем повторить |
| `compose_instances_unavailable`, `control_data_unavailable`, `promote_unavailable` | recovery, promote; журнал узла; оператору — `node_step_refused` | CLOSED | сбой программы узла: реализация служб без этой операции (выход 70); не ожидается на узле, эскалировать |
| `rejoin_session_absent` | wipe-slot, basebackup, promote; журнал узла; оператору — `node_step_refused` | CLOSED | нет живого сеанса записи этой операции на `host.lock` (сеанс закрыт или оборвался); ничего не выполнено; открыть сеанс той же командой и повторить |
| `rejoin_session_of_another_operation` | wipe-slot, basebackup, promote; журнал узла; оператору — `node_step_refused` | CLOSED | `host.lock` держит сеанс другой операции; ничего не выполнено; выяснить, чья операция идёт, не запускать вторую параллельно |
| `rejoin_session_deadline`, `rejoin_session_lost` | сеанс; журнал узла; оператору — `node_step_retry` | RETRY | сеанс узла исчерпал свой срок или потерял канал; повторить |
| `rejoin_session_malformed` | сеанс; журнал узла; оператору — `node_step_refused` | CLOSED | кадр сеанса не разобран; проверить версии CLI и программы узла |
| `slot_change_unsettled` | конец сеанса; журнал узла; оператору — `node_step_retry` | RETRY | сеанс ждал завершения очистки дольше её срока; проверить, не висит ли `wipe-slot`, повторить |
| `rejoin_marker_unreadable` | шаги возврата; журнал узла; оператору — `node_step_retry` или `node_step_refused` | RETRY / CLOSED | маркер в `/var/lib/metrilark-host/<slot>` не читается (75 — ввод-вывод, повторить; 65 — не файл или не UUID, проверить каталог) |
| `rejoin_marker_unremovable` | шаги открытия, сеанс; журнал узла; оператору — `node_step_refused` | CLOSED | маркер не удалён (выход 70); проверить каталог состояния узла |
| `wipe_refused_unsafe_entry` | wipe-slot; журнал узла; оператору — `node_step_refused` | CLOSED | в PGDATA ссылка на другое устройство, слишком глубокое дерево или иной небезопасный объект; очистка остановлена; разобрать каталог слота вручную, не обходя проверку |
| `slot_dir_not_a_directory` | wipe-slot, basebackup; журнал узла; оператору — `node_step_refused` | CLOSED | каталог слота или PGDATA — ссылка, другой владелец или другое устройство; проверить каталог слота |
| `slot_dir_unreadable` | wipe-slot, basebackup; журнал узла; оператору — `node_step_retry` | RETRY | ошибка ввода-вывода каталога слота; повторить |
| `slot_is_active_writer` | wipe-slot; журнал узла; оператору — `node_step_refused` | CLOSED | запись слота active; очистка невозможна; сверить слот и запись |
| `slot_not_retired_by_operation` | wipe-slot; журнал узла; оператору — `node_step_refused` | CLOSED | запись не retired этой операцией (нет `rejoin.retired` этой операции); сверить операцию и снимок |
| `slot_not_wiped_by_operation` | basebackup; журнал узла; оператору — `node_step_refused` | CLOSED | слот не очищен этой операцией; сначала `wipe-slot` той же операции |
| `pgdata_not_empty` | basebackup; журнал узла; оператору — `node_step_refused` | CLOSED | PGDATA не пуст после очистки; проверить каталог слота |
| `replication_login_missing` | basebackup; журнал узла; оператору — `node_step_refused` | CLOSED | логина репликации нет до R-14; остановиться, ждать R-14 |
| `journal_still_running` | wipe-slot; журнал узла; оператору — `node_step_retry` | RETRY | журнал слота не остановился; повторить, при повторении найти, что его запускает |
| `node_not_active_writer`, `node_promotion_mismatch`, `service_absent` | open-ingest, start-salt-rotator, open-api; журнал узла; оператору — `node_step_refused` | CLOSED | шаги открытия: запись не active этого слота, active-запись другой операции, или сервиса нет в файле Compose; сверить запись и операцию |
| `journal_socket_missing` | writer-sessions; журнал узла; оператору — `node_step_retry` | RETRY | сокета журнала слота нет; повторить, когда журнал запущен |
| `journal_socket_untrusted` | writer-sessions; журнал узла; оператору — `node_step_refused` | CLOSED | сокет журнала — не сокет учётной записи слота; проверить каталог `run` слота |
| `journal_socket_alias_unavailable`, `journal_connection_unavailable`, `writer_sessions_timeout` | writer-sessions; журнал узла; оператору — `node_step_retry` | RETRY | подсчёт сеансов не выполнен; повторить |
| `journal_options_untrusted`, `writer_sessions_unreadable`, `journal_socket_ssl` | writer-sessions; журнал узла; оператору — `node_step_refused` | CLOSED | параметры соединения или ответ журнала не те, что ожидаются; проверить журнал слота |
| `node_environment_not_test` | recovery-*; журнал узла; оператору — `node_step_refused` | CLOSED | `/etc/metrilark/node-environment` не говорит `test` или недоверенный; шаги восстановления только на тестовом узле |
| `recovery_session_timeout` | recovery-*; журнал узла; оператору — `node_step_retry` | RETRY | шаг восстановления исчерпал срок (оператор шагов восстановления видит любой ненулевой выход как закрытый сеанс) |
| `recovery_session_closed`, `recovery_instances_unconfirmed`, `coverage_unconfirmed`, `ledger_choice_unconfirmed`, `ledger_choice_stand_only` | recovery-*; журнал узла; оператору — `node_step_refused` | CLOSED | шаг восстановления отказал; см. runbook шага 9 восстановления |
| `coverage_record_busy` | recovery-*; журнал узла; оператору — `node_step_retry` | RETRY | хранилище среза занято; повторить |
| `step_missing`, `ssh_command_missing`, `step_unknown`, `step_arguments_invalid`, `step_line_too_long`, `step_slot_invalid`, `step_operation_invalid`, `step_source_is_the_slot` | разбор строки; журнал узла; оператору — `node_step_refused` (выход 64) | CLOSED | строка шага не из грамматики; ничего не выполнено; проверить версии CLI и программы узла |
| `step_not_one_shot`, `host_panicked`, `runtime_unavailable` | любой; журнал узла; оператору — `node_step_refused` | CLOSED | сбой программы узла (выход 70); проверить журнал узла, эскалировать |
| `promotion_receipts_unusable` | `failover run`, до первого шага | RETRY | каталог `promotions/` в `METRILARK__NODES__STATE_DIR` оператора нельзя создать или он не личный (не каталог, права шире 0700, чужой владелец, символьная ссылка); привести каталог к владельцу оператора и 0700 (или убрать чужой объект), повторить |
| `promotion_receipt_unwritable` | `failover run`, после `promote` | RETRY | квитанцию `promotions/<операция>.json` не удалось записать (диск, права, место); устранить причину и повторить ту же команду. Если узел уже повышен и повтор отвечает `already_promoted`, результат CLOSED (см. «Действия», шаг 5): не повышать заново, выяснить по узлу и журналу, что повышено |
| `promotion_receipt_corrupt` | `failover run`, чтение квитанции | CLOSED | `promotions/<операция>.json` не обычный файл, больше 4096 байт, не разбирается или относится к другой операции; файл не править и не удалять, сохранить копию, сверить с состоянием узла и эскалировать |
| `journal_failover_credentials_invalid` | `failover run`, `backup`, `reconcile`, `restore` до запуска | CLOSED | вход `failover` журнала (`METRILARK__JOURNAL_FAILOVER_DB__*`) задан без пригодного пароля: нужен ровно один из `password` или `password_file`, и секрет должен читаться; исправить настройки и запустить заново, ничего не выполнено |
| `db_connection` | `failover run`, журнал | RETRY | соединение с журналом не открылось или оборвалось (сеть, TLS, срок ожидания, закрытый пул; при открытии любая ошибка входа тоже сообщается так); проверить доступность журнала и вход `failover`, повторить ту же команду. |

#### Остаток `*.tmp` в `promotions/`

Квитанцию пишет `create_once` в `crates/ops/src/fencing/actor.rs`: полный временный файл `.<операция>.json.<случайный id>.tmp` создаётся с `create_new`, записывается, синхронизируется и привязывается жёсткой ссылкой к `<операция>.json`, затем временный файл удаляется. Окончательное имя появляется только вместе с полным содержимым, а читается только оно; остаток `*.tmp` после аварии (точка в начале имени, виден через `ls -a`) квитанцией не считается и повторную запись не блокирует. Если авария пришлась на момент после привязки, `.tmp` остаётся жёсткой ссылкой на готовую квитанцию: удаление `.tmp` её не затрагивает. Такой файл безвреден; его можно удалить, когда ни одно повышение не идёт. Файл `<операция>.json` удалять нельзя.

#### Журнал повышен, control-pg не повышается

Шаг `promote` узла сначала повышает журнал слота, затем `control-pg`. Если журнал уже вне восстановления, а `control-pg` не запущен или не выходит из восстановления, каждый повтор отвечает RETRY и дальше не продвигается: `control_plane_not_running` (сервис не запущен), `control_plane_not_promoted` (`pg_ctl promote -w` завершился успешно, а control file всё ещё говорит о восстановлении), `compose_failed` (`pg_controldata` или `pg_ctl promote -w` вернул ненулевой код, в том числе по своему ожиданию `-t 90`), `compose_timeout` (исчерпан бюджет шага, 5 минут без 10 секунд на ответ).

Что гарантирует программа узла в этом состоянии:
- запись слота остаётся `consuming` этой операции: `promote` запись не меняет;
- маркер `rejoin.closed` снимают только шаги открытия, а они требуют active-записи и отказывают (`node_not_active_writer`), так что программа узла не открывает ingest, API и salt rotator. `close-services` или `stop-writers` **другой** операции заменяет маркер, и следующий `promote` отказывает `writers_not_closed_by_operation`; тогда отправить `stop-writers` этой операции этому узлу и повторить `promote`;
- каждый повтор `promote` заново проверяет все условия (сеанс операции на `host.lock`, запись, `rejoin.closed`, закрытые writers, запущенный журнал) и не повышает журнал второй раз.

Программа узла сама не проверяет отсечение прежнего primary: его квитанцию до вызова `promote` требует операторская сторона. Перед ожиданием убедиться по квитанции и перечитать отсечение со стороны провайдера, DNS и выжившего узла.

Что проверить на кандидате (только чтение): `/opt/metrilark/host/compose.sh ps --all control-pg` (состояние контейнера), `/opt/metrilark/host/compose.sh logs control-pg` (журнал PostgreSQL), диск каталога `control_pg_dir` (`/srv/control-pg`). Устранить причину в базе control plane. Следующий шаг — повтор той же команды, который снова вызовет `promote`. Никогда не править `host.record` вручную и не переводить запись в active в обход команды.

## Когда эскалировать

Любое расхождение хоста, ключа, квитанции, состояния firewall, DNS, диска или записи кандидата передать оператору инфраструктуры и владельцу. При потере единственного подтверждения происхождения данных сохранять CLOSED и имеющиеся свидетельства. Нельзя очищать том ради повторной попытки.
