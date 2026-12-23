# Гейт этапа 4 (4-10) — финальный прогон

> Прогон на финальной сборке этапа, шаги 19–21 — в окне ClickHouse 20.12.2026. Удаление проекта через break-glass
> дошло до `deleted`; удаление организации клиента застряло в `deleting.purging` (Н-10, дефект продукта). После
> исправления Н-10 (`7f22c6c58`) та же организация дошла до `deleted` с первого тика воркера, новая организация с
> принятым и непринятым приглашением — тоже; шаг 21 повторён на удалённой org (шаги 23–28).
> Вердикт ниже — предложение, не решение.

## Стенд

- Сборка: `fc7d5ba80` (`work/stage-4`, «merge: stage-4 documentation closure»), ветка `t/4-10-final`, worktree чистый
  на момент сборки. Всё до шага 21 шло на ней.
- Повторная съёмка подсказки медленной загрузки (Н-9) шла на frontend `fc7d5ba80` + один файл
  `frontend/src/components/reports/slow-load-hint.tsx` из `de4b315d2`; backend — тот же бинарник `fc7d5ba80`
  (`staging-up.sh stop` → файл → `pnpm build` → `staging-up.sh start`, тот запускает процессы с `--no-build`, cargo не
  собирал). После съёмки файл возвращён (`git checkout HEAD -- …`), дерево чистое.
- Слияния после `fc7d5ba80` — `e342a84b5`, `7d8e7782d`, `de4b315d2` (`git diff --stat fc7d5ba80 de4b315d2`): в
  `frontend/src` меняется только `slow-load-hint.tsx` (короче текст, `leading-5`); в `crates` — `cfg(test)` →
  `cfg(all(test, feature = "test-hooks"))` у тестового метода `FileWork::with_size_cap` и перенос тестов
  `crates/processing/src/job.rs` в `job/tests.rs`; остальное — unit-тесты frontend (`goal-create-refresh`,
  `goal-report-refresh`, `slow-load-layout`), CI-скрипты, файл правил Grafana, runbook и решения. Поведение продукта,
  кроме файла подсказки, они не меняют.
- `scripts/dev/staging-up.sh up --journal light`, новый каталог состояния `stand.final4` во временной папке сессии;
  compose-проект `metrilark-stand-1a31f80d87de`. Стенд поднялся за 85 с (T0 ≈ 22:41 UTC). Прошлый стенд снят его же
  скриптом, контейнеров и томов его проекта не осталось.
- Учётные данные: пароль demo owner — файл из `METRILARK_LIVE_DEMO_PASSWORD_FILE` (`<state>/secrets/`); доступ
  оператора — `staging-up.sh operator-env`. Пароль клиента прохода G1 — тестовая константа `BILLING_PASSWORD` из
  `frontend/e2e-shared/billing-live-flow.ts`. В отчёт ничего не выписано.
- Прогон: 19.12.2026, 22:33–23:50 UTC; шаги 19–21 и повторная съёмка — 20.12.2026, 01:07–01:30 UTC, в окне
  ClickHouse 01:00–03:00 UTC.
- Доказательства сохранены в репозитории, в `docs/reviews/stage-4-gate-evidence/` (около 4 МБ): текстовые результаты
  (JSON матрицы прав, логи спек, портфеля, оплаты, бэкапа и шагов окна, замеры подсказки, три сетевых лога целей,
  статусы удаления, `stage-4-gate-evidence/org-purge-timeline.json`, лог воркера новой сборки) и 21 ключевой снимок
  в `stage-4-gate-evidence/shots/`. **Форма ссылок:** каждый сохранённый файл указан путём относительно папки этого
  отчёта — `stage-4-gate-evidence/<файл>` или `stage-4-gate-evidence/shots/<снимок>.png`. Снимок, названный без
  такого пути и с пометкой «снимок не сохранён», в репозиторий не попал. Остальное — полный набор снимков (около 90),
  файлы сессий браузера (`*-state.json`, с cookie), `customer.json` (в нём пароль тестового клиента) — было только во
  временной папке сессии (`<state>/evidence/`) и не сохранено. Пути вида `<state>/evidence/…` в командах ниже —
  куда команда писала на стенде. Абсолютные пути в логах заменены на `<wt>`, `<state>`, `<home>`.

### Какая сборка у какого шага

- **`fc7d5ba80`:** шаги 1–21 и вся визуальная проверка шага 15, кроме повторной съёмки подсказки (она — `fc7d5ba80` +
  `slow-load-hint.tsx` из `de4b315d2`, см. выше).
- **`7f22c6c58`** (`work/stage-4` с исправлением Н-10, Н-11 и подсказки; ветка `t/4-10-final` перебазирована на него):
  только шаги 23–28 — завершение очистки организации клиента, повтор шага 21 на удалённой org, новая организация с
  приглашениями через break-glass, пересъёмка `/o/[org]/projects`, повтор `gate-context-4`. Сборка 20.12 01:56–01:57 UTC:
  `staging-up.sh stop` → `python3 -I scripts/ci/staging_build.py` (cargo `release`, 5 бинарников; cargo сообщил
  `Finished … in 42.50s`) → `pnpm build` во `frontend` (несколько секунд: компиляция 0,8 с, TypeScript 1,6 с; общее
  время отдельно не замерялось) → миграции control plane тем же вызовом, что `migrate()` в `staging-up.sh`
  (`metrilark migrate` из `STAND_BIN_DIR` с `METRILARK__MIGRATION_DB__*`, пароль — файл `secrets/control-pg-admin`) →
  `staging-up.sh start` (`--no-recreate`, данные на месте, старт 11 с). Перед сборкой свободно 98 ГБ.
- Шаги 1–20 шли на `fc7d5ba80` и на `7f22c6c58` **не перезапускались** (кроме `gate-context-4`, шаг 28). Страница
  проектов организации в удалении проверена только на `7f22c6c58`.
- `git diff --stat fc7d5ba80 7f22c6c58 -- crates migrations frontend/src`: 17 файлов, +993/−344.
  - `frontend/src`: `app/o/[org]/projects/page.tsx`, новый `components/deletion/organization-projects.tsx`,
    `lib/deletion/deletion-cancel-rule.ts`, `components/reports/slow-load-hint.tsx` — страница проектов организации в
    удалении (Н-11) и подсказка (Н-9).
  - Поведение backend, изменённое **после** шагов 1–20: (1) воркер удаления повторяет задачу с исчерпанными
    попытками раз в 24 ч и один раз сразу после старта (`crates/processing/src/deletion/runner.rs`,
    `EXHAUSTED_RETRY_AFTER`; комментарий в `crates/storage/src/deletion_runner/jobs.rs`); (2) очистка организации сама
    удаляет письма и токены приглашений через функцию `invitation_mail_purge` (миграция `202612200002`, манифест
    схемы, `cp_purge.rs`).
  - Без влияния на работу: `cfg(test)` → `cfg(all(test, feature = "test-hooks"))` у тестового метода
    `FileWork::with_size_cap` в `crates/api/src/exports/job.rs`; перенос тестов `job.rs` → `job/tests.rs`; живые тесты
    очистки приглашений и воркера.

## Итог по пунктам

| № | Пункт | Статус | Доказательство |
|---|---|---|---|
| G1 | Путь нового клиента | ПРОЙДЕН: на `fc7d5ba80` удаление организации не завершалось (Н-10); на `7f22c6c58` та же организация дошла до `deleted` (шаг 23) | проход через кабинет, снимки `g1-01…g1-19` (сохранены `stage-4-gate-evidence/shots/g1-02-projects-no-deletions.png`, `stage-4-gate-evidence/shots/g1-09-team-invitation.png`, `stage-4-gate-evidence/shots/g1-11-subscription-active.png`, `stage-4-gate-evidence/shots/g1-14-projects-in-deletion.png`, `stage-4-gate-evidence/shots/g1-19-organization-in-deletion.png`; остальные — снимок не сохранён); спеки `integration`, `staging-smoke`, `overview`, `auth-management`; `stage-4-gate-evidence/window-steps.log`; шаг 23 |
| G2 | `/v1/orgs/{org}/…`: роль × операция; чужая / несуществующая / удаляемая / удалённая org → 403 `not_member` | ПРОЙДЕН, включая org в `deleted` (шаг 24, `7f22c6c58`) | `stage-4-gate-evidence/gate-authz.json` (470/0/0), `stage-4-gate-evidence/gate-authz-deleted.json` (537/0/0, `deleting.purging`), `stage-4-gate-evidence/gate-authz-deleted-final.json` (537/0/0, `deleted`) |
| G3 | Удаление: отмена до fence, break-glass, очистка | ПРОЙДЕН на `7f22c6c58`: отмена, break-glass, очистка проекта и организации (две организации с приглашениями дошли до `deleted`) | `gate-context-4` (после Н-7), проход G1 (`stage-4-gate-evidence/shots/g1-14-projects-in-deletion.png`; `g1-15…g1-17` — снимок не сохранён), `stage-4-gate-evidence/window-steps.log`, `stage-4-gate-evidence/org-purge-timeline.json`, шаги 23 и 25 |
| G4 | «Оплата» (G-27) | ПРОЙДЕН | `stage-4-gate-evidence/stand-billing.log`; `stage-4-gate-evidence/billing.live.spec-231009.log` 5/5; проход G1 (`stage-4-gate-evidence/shots/g1-11-subscription-active.png`; `g1-10` — снимок не сохранён) |
| G5 | Права потеряны посреди сессии | ПРОЙДЕН | `stage-4-gate-evidence/gate-context-4.live.spec-224701.log` |
| G6 | Нулевой трафик | ПРОЙДЕН | там же |
| G7 | «Ошибка — не ноль» | ПРОЙДЕН | там же |
| G8 | Враждебные строки (S-7) | ПРОЙДЕН | `stage-4-gate-evidence/hostile-strings.live.spec-225101.log` 5/5; снимок `stage-4-gate-evidence/shots/deleting-scheduled-390-dark.png` (враждебное имя в разделе удаления) |
| G9 | Экспорт, реестр ключей, аудит через кабинет | ПРОЙДЕН | `exports` 3/3, `property-keys` 4/4, `registry-hold` 2/2, `audit` 1/1; экспорт клиентом (`g1-12` — снимок не сохранён; `stage-4-gate-evidence/zz-customer-4.live.spec-234559.log`) |
| G10 | Портфель 100 проектов, 1 / 5 / 10 млн | ПРОЙДЕН (замер записан) | `stage-4-gate-evidence/portfolio-load.log` |
| G11 | Контекст frontend | ПРОЙДЕН | `stage-4-gate-evidence/gate-context-4.live.spec-224701.log` |

## Шаги прогона

Все времена — UTC, 19.12.2026. Каждая живая спека — отдельным запуском, `--trace off`.

| Шаг | Старт | Команда | Результат |
|---|---|---|---|
| 1 | 22:39 | `staging-up.sh up --journal light --state-dir <state>` | стенд готов ~22:41; первая попытка остановилась на проверке памяти Docker (чужой контейнер другой сессии), повтор прошёл |
| 2 | 22:42 | `staging-up.sh operator-env` | готово |
| 3 | 22:44 | `stand_gate_authz.py --output <state>/evidence/gate-authz.json` | pass 470, fail 0, inconclusive 0, skipped 63, код 0 |
| 4 | 22:47 | `gate-context-4.live.spec.ts` | 5 passed, 1 failed — дефект теста (Н-7), исправлен; повтор — шаг 28 |
| 5 | 22:51 | `hostile-strings.live.spec.ts` | 5/5 passed |
| 6 | 22:55 | `integration.live.spec.ts` | 1/1 passed |
| 7 | 22:58 | `realtime.live.spec.ts` | 2/2 passed |
| 8 | 23:01 | `exports.live.spec.ts` | 3/3 passed |
| 9 | 23:04 | `property-keys.live.spec.ts` | 4/4 passed |
| 10 | 23:06 | `registry-hold.live.spec.ts` | 2/2 passed |
| 11 | 23:07 | `audit.live.spec.ts` | 1/1 passed |
| 12 | 23:08 | `stand_billing.py` | PASS: trial принят за 4,7 с, стоп-точка на 41,1 с, 202 через 45,2 с после «Оплатить», `paid_100k` активен |
| 13 | 23:10 | `billing.live.spec.ts` | 5/5 passed |
| 14 | 23:13 / 23:16 / 23:19 | `staging-smoke`, `overview`, `auth-management` | по 1/1 passed |
| 15 | 23:20–23:47 | визуальная проверка (ниже) | частями; см. раздел «Визуальная проверка» |
| 16 | 23:43–23:47 | проход клиента через кабинет (ниже) | пройден до запроса удаления; Н-8 (не воспроизведено) |
| 17 | 23:29 | `portfolio_load.py setup / seed / measure` | см. G10 |
| 18 | 23:24 | проверка бэкапа стенда | см. «Бэкап стенда» |
| 19 | 20.12 01:07 | `live_stack.py deletion-run --project prj_01ma8b05aged5tywm2gbrz3m6y --request-ref gate-4-10`, затем `--organization org_01ma8b056zfp58v29t045g8cc5` | оба кода 0, «deletion fenced» (registry_seq 6 и 7); у `cp_operator_cli` после вызова `rolpassword IS NULL`, `VALID UNTIL infinity` |
| 20 | 01:07–01:27 | очистка воркером | проект: `deleted` в 01:20:35, через 13 мин 23 с после fence; организация: `deleting.purging`, `last_error = deletion_runner_database` (Н-10); по сохранённому журналу шагов — 1 неудачная попытка на 01:10 UTC (`stage-4-gate-evidence/window-steps.log:17`); по выводу сессии перед перезапуском — 2 (файла нет); в любом случае меньше 5, задача не была исчерпавшей попытки |
| 21 | 01:24 | `stand_gate_authz.py --output <state>/evidence/gate-authz-deleted.json --extra-org org_01ma8b056zfp58v29t045g8cc5` | код 0: pass 537, fail 0, inconclusive 0, skipped 63; org была в `deleting.purging`, не в `deleted` |
| 22 | — | `staging-up.sh down` | не выполнялся намеренно: стенд оставлен работающим |

Шаги 23–28 — 20.12.2026, сборка `7f22c6c58`, то же окно ClickHouse.

| Шаг | Старт | Команда | Результат |
|---|---|---|---|
| 23 | 01:56–02:00:46 | `stop` → сборка → `metrilark migrate` → `start`; наблюдение за `deletion_job` организации клиента | миграция `202612200002` записана; org клиента `deleted` в 02:00:46, первая же попытка после старта (`stage-4-gate-evidence/org-purge-timeline.json`) |
| 24 | 02:01:52 | `stand_gate_authz.py --output <state>/evidence/gate-authz-deleted-final.json --extra-org org_01ma8b056zfp58v29t045g8cc5` | код 0: pass 537, fail 0, inconclusive 0, skipped 63; org в `deleted` |
| 25 | 02:01:02–02:05:46 | новая org: владелец, приглашение принято, второе не принято, запрос удаления, `live_stack.py deletion-run --organization org_01ma8jwqaket1veytwy0vtg3fs --request-ref gate-4-10` | «deletion fenced: registry_seq=9»; fence 02:01:23 → очистка закоммичена 02:02:47 → `deleted` 02:05:46; в конце `last_error` задачи пустой (`null`), `deletion_runner_database` нет (`stage-4-gate-evidence/org-purge-timeline.json`). Были ли неудачные попытки до успеха, по файлу не видно: успех сбрасывает `attempts` |
| 26 | 02:01–02:06 | пересъёмка `/o/[org]/projects` этой org: запланировано / fence / удалена, владелец и участник | см. «Пересъёмка страницы проектов» |
| 27 | 02:02:37 | снимок страницы проектов активной demo org | без изменений |
| 28 | 02:02:05 | `gate-context-4.live.spec.ts` | 5 passed, 1 failed — лимит удалений demo org (`deletion_rate_limited`), см. ниже |

### Шесть спек 4-13

| Спека | Запуск (UTC) | Результат |
|---|---|---|
| `audit.live.spec.ts` | 23:07 | 1 passed |
| `realtime.live.spec.ts` | 22:58 | 2 passed |
| `hostile-strings.live.spec.ts` | 22:51 | 5 passed |
| `property-keys.live.spec.ts` | 23:04 | 4 passed |
| `registry-hold.live.spec.ts` | 23:06 | 2 passed |
| `exports.live.spec.ts` | 23:01 | 3 passed |

Повторных запусков не было.

## Результаты по пунктам

### G1 — путь клиента (шаг 16)

Новый клиент прошёл путь в кабинете стенда через Playwright (браузерная панель не открывает стенд из-за
самоподписанного сертификата; спеки стенда работают так же, с `ignoreHTTPSErrors`). Входа demo owner в этом проходе нет.
Выводы спек прохода — `stage-4-gate-evidence/zz-customer-1.live.spec-234305.log`,
`stage-4-gate-evidence/zz-customer-2.live.spec-234311.log`, `stage-4-gate-evidence/zz-customer-3.live.spec-234346.log`,
`stage-4-gate-evidence/zz-customer-3.live.spec-234545.log`, `stage-4-gate-evidence/zz-customer-4.live.spec-234559.log`,
`stage-4-gate-evidence/zz-customer-5.live.spec-234643.log`. Из снимков `g1-*` сохранены
пять (ниже указаны путём); остальные `g1-*` — снимок не сохранён.

1. Регистрация `gate-customer-…@example.test` → письмо в mailpit → пароль → сессия открыта на `/organizations/new`.
2. Организация «Клиент …», проект «Сайт …» с доменом `demo.metrilark.localhost`; на «Проектах» раздела «Проекты в
   удалении» нет и пустого промежутка нет (`g1-01` — снимок не сохранён;
   `stage-4-gate-evidence/shots/g1-02-projects-no-deletions.png`).
3. Экран подключения (`g1-03`): «Выдать токен и открыть сайт» → диагностический токен → демо-сайт с ключом проекта →
   диагностика 202 → «События принимаются» (`g1-04`); токена в разметке страницы нет.
4. Три посетителя (`utm_source` newsletter ×2, search ×1), 11 событий, 2 события `signup`.
5. Обзор с данными (`g1-05`), отчёт `utm_source` с newsletter (`g1-06`).
6. Цель «Регистрация» (событие `signup`) создана в диалоге; после свежей загрузки экрана — 2 достижения (`g1-07`, `g1-07a`). См. Н-8.
7. Воронка «Покупка»: `/pricing` → `/checkout` → `signup`, дошли 3 / 3 / 2 (`g1-08`).
8. Приглашение `gate-teammate-…@example.test` в команду — отправлено (`stage-4-gate-evidence/shots/g1-09-team-invitation.png`).
9. Fake-оплата `paid_100k`: страница провайдера (`g1-10`) → «Оплатить» → возврат → «Оплата подтверждена.», «Подписка активна»,
   тариф «paid_100k» (`stage-4-gate-evidence/shots/g1-11-subscription-active.png`).
10. Экспорт проекта через «Запустить экспорт» → «Готов» → скачан zip 23 276 байт (`g1-12`).
11. Удаление проекта со step-up (`g1-13`) → на «Проектах» раздел «Проекты в удалении» с датой отмены
    (`stage-4-gate-evidence/shots/g1-14-projects-in-deletion.png`) → ссылка ведёт в настройки проекта (`g1-15`) →
    «Отменить удаление» → кнопка «Удалить проект» вернулась (`g1-16`, `g1-17`).
12. Удаление проекта запрошено снова, затем удаление организации со step-up (`g1-18`;
    `stage-4-gate-evidence/shots/g1-19-organization-in-deletion.png`) — для шагов 19–20.

Клиентские данные прохода: org `org_01ma8b056zfp58v29t045g8cc5`, проект `prj_01ma8b05aged5tywm2gbrz3m6y`
(`<state>/evidence/customer.json` — не сохранён: в нём пароль, тестовая константа). Fence и очистка этой org — шаги 19–20:
проект удалён, организация — нет (Н-10).

### G2 — матрица прав

`python3 -I scripts/ci/stand_gate_authz.py --state-dir <state> --output <state>/evidence/gate-authz.json`
(`stage-4-gate-evidence/gate-authz.json`).
**pass 470, fail 0, inconclusive 0, skipped 63**, код 0. Чужая и несуществующая org — везде 403 `not_member`.
Шаг 21, тот же вызов с `--extra-org org_01ma8b056zfp58v29t045g8cc5` (`stage-4-gate-evidence/gate-authz-deleted.json`):
**pass 537, fail 0, inconclusive 0, skipped 63**, код 0 — org клиента везде 403 `not_member`. Тогда org была в
`deleting.purging`. Шаг 24 (`7f22c6c58`), org в `deleted` (`stage-4-gate-evidence/gate-authz-deleted-final.json`):
**pass 537, fail 0, inconclusive 0, skipped
63**, код 0; все 67 запросов к удалённой org — 403 `not_member`, как к чужой и несуществующей.

Правило для участника удалённой организации: членства очистка удаляет (таблица `membership` в списке проверки
воркера, строк нет), поэтому бывший владелец или участник получает тот же 403 `not_member` «Нет доступа к этой
организации.», что и посторонний. Проверено сессиями: владелец org клиента — `GET …/deletion` 403 `not_member` уже в
`deleting.verifying` (01:59:59, `stage-4-gate-evidence/deletion-status.log`; почему раньше `deleted` — в разделе шагов 23–28); владелец и
участник новой org после `deleted` — на «Проектах» «Нет доступа к этой организации.» (шаг 26; там же лишняя кнопка
«Повторить», Н-13).

### G3 — удаление

- Отмена в окне до fence — пройдена дважды: `gate-context-4` (раздел «Проекты в удалении» → настройки → отмена; тест
  исправлен по Н-7, см. ниже) и проход клиента (шаг 11).
- Break-glass (`stage-4-gate-evidence/window-steps.log`): `live_stack.py deletion-run` для проекта (01:07:12) и для организации
  (01:07:16) — код 0, «deletion fenced». После каждого вызова у `cp_operator_cli` `rolpassword IS NULL`,
  `rolvaliduntil = infinity`. В `audit_event` организации: `operator.break_glass_deletion` + `project.deletion_fenced`
  и `operator.break_glass_deletion` + `organization.deletion_fenced` (actor `operator`), затем `project.deleted` (system).
- Очистка проекта: `deleted` в 01:20:35, через 13 мин 23 с после fence. Проверка воркера (`deletion_job.verification`):
  в ClickHouse 0 строк в `visits`, `agg_15m`, `agg_day`, `diag_daily`, `diag_purge`, `dirty_days`, `events_raw`,
  `quarantine`, `agg_dim_daily`, `events_raw_staging`; журнал 0; экспорты 0; таблицы control plane пустые. Отдельный
  подсчёт в ClickHouse по uuid проекта — 0 в `events_raw`, `events_raw_staging`, `visits`, `agg_day`, `agg_15m`,
  `agg_dim_daily`, `dirty_days`; контроль — у проекта demo 26 строк `events_raw` на месте.
- Другой клиент читает свои данные: после очистки demo owner получил обзор проекта demo — 200 с данными
  (`stage-4-gate-evidence/fixed-hint-dialog.json`).
- Очистка организации на `fc7d5ba80`: `deleting.purging`, неудачные попытки с `deletion_runner_database` (Н-10): по
  сохранённому журналу шагов — 1 на 01:10 UTC (`stage-4-gate-evidence/window-steps.log:17`), по выводу сессии перед
  перезапуском — 2 (файла нет); в любом случае меньше 5. До
  `deleted` не дошла. На `7f22c6c58` — дошла (шаги 23 и 25, ниже).

### Окно после исправления Н-10 (шаги 23–28, сборка `7f22c6c58`)

**Миграция.** В `public._sqlx_migrations`: `202612200002 | success t | 2026-12-20 01:57:30`. Функция
`invitation_mail_purge(uuid)`: владелец `cp_owner`, `SECURITY DEFINER`, ACL `cp_owner=X/cp_owner,
cp_deletion_runner=X/cp_owner` — EXECUTE только у `cp_deletion_runner` (и у владельца).

**После `start`.** Проект demo — 26 строк `events_raw` (как до остановки). Проект клиента — `deleted`
(01:20:35), `property_keys` demo — `deleted`, проект с длинным именем — `deleted` (01:31:36), два проекта спек — в
`deleting.scheduled`, как были.

**Шаг 23 — организация клиента `org_01ma8b056zfp58v29t045g8cc5`:**

| Время UTC | Состояние `deletion_job` | attempts / last_error | Приглашения / outbox / токены |
|---|---|---|---|
| 01:10:36 | `deleting.purging` | 1 / `deletion_runner_database` (`stage-4-gate-evidence/window-steps.log:17`) | — |
| 01:56:02 (до `stop`) | `deleting.purging` | 2 / `deletion_runner_database` — только по выводу сессии, файла нет | 1 / 1 / 1 — по выводу сессии, файла нет |
| 01:57:46.129 | воркер новой сборки запущен (`stage-4-gate-evidence/worker-7f22c6c58.log`, первая строка) | — | — |
| 01:57:47.556 | очистка control plane закоммичена → `deleting.verifying` (`purged_at`, `stage-4-gate-evidence/org-purge-timeline.json`) | 0 / — | 0 / 0 / 0 в 01:57:52 — по журналу сессии |
| 01:59:46.429 | цикл сборщика, которого ждёт проверка (`builder_cycle_at`, там же) | — | — |
| 02:00:46.925 | **`deleted`** (`completed_at` и аудит `organization.deleted`, там же) | 0 / — | — |

- Это не повтор *исчерпанной* задачи: по сохранённому журналу шагов — 1 неудачная попытка на 01:10 UTC, по выводу
  сессии перед перезапуском — 2 (файла нет); в любом случае меньше 5, задача не была исчерпавшей попытки. Задача пошла сразу после старта, потому что ожидание
  после неудачи (`RETRY_AFTER`, 288 мин) хранится в памяти воркера и рестарт его сбрасывает. Ветка «исчерпанная задача
  раз в 24 ч и сразу после старта» на стенде не срабатывала. В `stage-4-gate-evidence/worker-7f22c6c58.log` строк об очистке нет —
  успешный шаг на уровне INFO не пишется; переход виден только по `deletion_job` и аудиту.
- `deletion_job.verification`: ClickHouse 0 строк в `visits`, `agg_15m`, `agg_day`, `diag_daily`, `diag_purge`,
  `dirty_days`, `events_raw`, `quarantine`, `agg_dim_daily`, `events_raw_staging`; detached/inactive parts 0; журнал
  0; экспорты 0; control plane `with_rows: []` по 20 таблицам, среди них `membership` и `invitation`. Отдельный
  подсчёт в ClickHouse по uuid проекта org — 0 во всех девяти таблицах.
- Строки `organization` и `project` остаются (по одной) — запись об удалённой организации, данные из них не читаются.
- Аудит: `organization.deleted` (actor `system`) в 02:00:46.925 на задачу `01a290b3-6c4f-…` (`stage-4-gate-evidence/org-purge-timeline.json`).
- Статус удаления для бывшего владельца в 01:59:59 (`stage-4-gate-evidence/deletion-status.log`): org и проект — 403 `not_member`. Это
  раньше `deleted` (02:00:46), но после коммита очистки (01:57:47): членства удаляются внутри шага очистки control
  plane — `DELETE FROM public.membership` (`crates/storage/src/deletion_runner/cp_purge.rs:83`) в той же транзакции,
  что приглашения (`:84`), коммит — `cp_purge.rs:43`; после него задача в `deleting.verifying`, а проверка API видит
  пользователя уже не членом. Пока очистка падала (Н-10, транзакция откатывалась), членство оставалось, и в
  `deleting.purging` владелец получал 200 (`stage-4-gate-evidence/deletion-status.log`, 01:07–01:10).

**Шаг 25 — новая организация с приглашениями** `org_01ma8jwqaket1veytwy0vtg3fs` («Удаляемая 0b2e5918»), спека-скрипт
во временной папке, не коммитится (её вывод — `stage-4-gate-evidence/zz-fresh-org.live.spec-020102.log`). Все времена ниже — из
`stage-4-gate-evidence/org-purge-timeline.json` (аудит и `deletion_job`):

| Время UTC | Событие |
|---|---|
| 02:01:04.590 | `organization.created` (новый владелец, письмо регистрации 1) |
| 02:01:04.785 / 04.967 | `member.invited` ×2 (письма ушли, оба доставлены в mailpit) |
| 02:01:05.291 | `invitation.accepted` — первое приглашение принято, у участника сессия |
| 02:01:06.514 | `organization.deletion_requested` и `invitation.revoked` — непринятое приглашение отозвано самим запросом удаления |
| 02:01:23.396 | `operator.break_glass_deletion` + `organization.deletion_fenced` (`operator`), registry_seq 9 (вывод команды — по журналу сессии) |
| 02:01:46.46 | fence подтверждён (`fence_acked_at`) |
| 02:02:47.381 | очистка закоммичена → `deleting.verifying` (`purged_at`; в 02:02:46 сессия ещё видела `deleting.purging`) |
| 02:04:46.429 | цикл сборщика для проверки (`builder_cycle_at`) |
| 02:05:46.863 | `organization.deleted` (`system`), **`deleted`** через 4 мин 23 с после fence; в конце `last_error` пустой (`null`), `deletion_runner_database` нет. Число неудачных попыток до успеха по файлу не показать: успешная очистка сбрасывает `attempts` (`stage-4-gate-evidence/org-purge-timeline.json:22`) |

- До очистки: приглашение `accepted` — outbox 1, токен 1; приглашение `revoked` (не принятое) — outbox 1, токен 1;
  членств 2. После очистки (прочитано в 02:04:51): приглашений 0, outbox 0, токенов 0, членств 0. Счётчики — по
  журналу сессии, в `stage-4-gate-evidence/org-purge-timeline.json` переписаны вручную. Пароль `cp_operator_cli` после вызова снят
  (`rolpassword IS NULL`, `VALID UNTIL infinity`; по журналу сессии).
- Оговорка: приглашение, которое «осталось ожидающим», до fence не дожило — запрос удаления отзывает непринятые
  приглашения. Строки outbox и токена у него были, их очистка и проверялась.

**Шаг 28 — `gate-context-4` на `7f22c6c58`:** 5 passed, 1 failed. Упал тест «нулевой трафик + отмена» на последнем
запросе: повторный запрос удаления проекта → 429 `deletion_rate_limited` (`stage-4-gate-evidence/gate-context-4.live.spec-020205.log`).
Исправленная проверка Н-7 («Удалить проект» после отмены) стоит раньше этого запроса и выполнилась — иначе тест упал
бы на ней; но в логе есть только строка падения, отдельной записи о прошедшей проверке нет, и целиком тест зелёным
не был ни разу.
Причина: лимит 5 запросов удаления на org — скользящие 24 ч, а не сутки UTC: 4 запроса 19.12 (22:47–23:20) + 1 этого
запуска = 5. Слот освобождается в 22:47 UTC 20.12. Дефектом продукта не считаю.

### Пересъёмка страницы проектов (шаги 26–27, сборка `7f22c6c58`)

Playwright, `deviceScaleFactor: 2`, по сессии на роль (владелец — с регистрации, участник — с принятого приглашения;
входов паролем нет). Каждое состояние снято в 390 и 1440, светлой и тёмной темах (16 снимков
`fresh-<состояние>-<роль>-<ширина>-<тема>.png`); сохранены шесть, перечислены ниже, остальные — снимок не сохранён.
Вывод спеки — `stage-4-gate-evidence/zz-fresh-org.live.spec-020102.log`,
`stage-4-gate-evidence/zz-fresh-org.live.spec-020128.log`, `stage-4-gate-evidence/zz-fresh-org.live.spec-020638.log`.

| Состояние | Роль | Текст на «Проектах» (под баннером) | Ссылка «Отменить удаление» | Блоков ошибки |
|---|---|---|---|---|
| запланировано | владелец | «Проекты и отчёты недоступны, пока организация ожидает удаления. Отменить удаление можно до 27 декабря 2026 г. в 02:01 UTC.» | 1 | 0 |
| запланировано | участник | «… ожидает удаления. Отменить удаление может владелец организации.» | 0 | 0 |
| fence / очистка | оба | «Проекты и отчёты организации удаляются и больше недоступны.» — одна строка | 0 | 0 |
| удалена | оба | портфель с выбором периода и среды, строка «Нет доступа к этой организации.» и под ней красный блок ошибки с тем же текстом и кнопкой «Повторить» (Н-13) | 0 | 1 |

- Н-11 исправлен: после fence вместо «Отчёт сейчас недоступен…» с «Повторить» — одна строка состояния.
- Активная demo org (снимки `fresh-demo-active-projects-{390-light,1440-dark}.png` — снимок не сохранён; вывод — `stage-4-gate-evidence/zz-demo-projects.live.spec-020237.log`): ошибок 0, в «Проектах в удалении» 2 записи (проекты спек в
  `deleting.scheduled`) — как до сборки.
- Снимки в папке доказательств: `stage-4-gate-evidence/shots/fresh-scheduled-owner-390-light.png`,
  `stage-4-gate-evidence/shots/fresh-scheduled-member-390-light.png`,
  `stage-4-gate-evidence/shots/fresh-scheduled-member-1440-dark.png`, `stage-4-gate-evidence/shots/fresh-fenced-owner-1440-dark.png`,
  `stage-4-gate-evidence/shots/fresh-fenced-member-390-light.png`, `stage-4-gate-evidence/shots/fresh-deleted-owner-390-light.png`.

### G4 — оплата

- `stand_billing.py` — PASS (см. шаг 12).
- `billing.live.spec.ts` — 5/5: неоплаченная org с автоудалением и данными, отказ в оплате, pending → active,
  повторный возврат с checkout ничего не запускает, смена тарифа.
- Повтор, перестановка и потеря вебхука, сверка с провайдером: инструмента на стенде нет. Их доказывают тесты API на
  fake-провайдере (в этом прогоне не запускались): `crates/api/src/billing/webhook_tests.rs`
  (`webhook_replay_reorder_loss`, `lost_webhook_reconciled_in_one_pass`,
  `webhook_rejects_bad_signature_and_stale_timestamp_401`, `webhook_cookie_ignored_without_signature_401`);
  `reconcile_tests/checkouts.rs`; `reconcile_tests.rs`; `checkout_tests.rs`; `change_tests.rs`;
  `crates/billing/src/fake/signature.rs`.

### G5–G7, G11 — контекст frontend

`gate-context-4.live.spec.ts`: потеря прав, ошибка не ноль, фильтр источника и цель в URL с Back/Forward, поздний
ответ после смены среды, «Обработка задержана» ≠ «Нет недавних событий» — passed. Нулевой трафик — passed
(та же часть теста, что упала на Н-7, проверку нулевого трафика прошла до отмены).

### G8 — враждебные строки

`hostile-strings.live.spec.ts` 5/5. Враждебное имя проекта в разделе «Проекты в удалении» показано текстом
(`stage-4-gate-evidence/shots/deleting-scheduled-390-dark.png`).

### G9 — экспорт, реестр, аудит

`exports` 3/3, `property-keys` 4/4 (прошлая ошибка step-up Н-4 ушла), `registry-hold` 2/2, `audit` 1/1;
экспорт клиентом через кабинет — шаг 16.

### G10 — портфель

Org `org_01ma8a7k1tfegbyx99ee5zr26p`, 100 проектов, цель pageview `/checkout` в каждом; события 19.12.2026 UTC вставлены
в `events_raw`. 20 запросов на точку.

| Событий сегодня | compare | p50, с | p95, с | max, с | 503 |
|---|---|---|---|---|---|
| 1 млн | previous_period | 0,38 | 0,41 | 0,55 | 0/20 |
| 1 млн | none | 0,39 | 0,42 | 0,56 | 0/20 |
| 5 млн | previous_period | 1,83 | 2,12 | 2,86 | 0/20 |
| 5 млн | none | 1,95 | 2,30 | 2,33 | 0/20 |
| 10 млн | previous_period | — | — | — | 20/20 |
| 10 млн | none | — | — | — | 20/20 |

До 5 млн включительно 503 нет; на 10 млн все запросы — 503 `temporarily_unavailable`. Правило карточки («если 503
раньше 5 млн — поднять бюджет») не срабатывает. В сухом прогоне на 10 млн было 4–6 из 20 (Н-3).

### Бэкап стенда (шаг 18)

- Бакет `backups` настоящего Garage стенда: ListObjectsV2 — 200, ListObjectVersions — 501 `NotImplemented`,
  GetBucketVersioning — 200 (`stage-4-gate-evidence/backup-check.log`).
- `cargo test -p metrilark-ops --test restore_verify_live copy_sha256` — 10 passed: без ключа
  `METRILARK__RESTORE_VERIFY__SINGLE_VERSION_STAND` проверка отвечает `backup_bucket_versions_unsupported`,
  с ключом проходит с `single_version_stand`.
- `metrilark restore verify` против самого стенда не запускался: ему нужен полный журнал и сессия restore drill.

## Визуальная проверка (шаг 15)

Playwright, `deviceScaleFactor: 2`. Снимки делались в `<state>/evidence/shots/`; в репозитории — только указанные
путём `stage-4-gate-evidence/shots/…`, остальные группы помечены «снимок не сохранён». Выводы спек визуальной
проверки — `stage-4-gate-evidence/zz-final-visual.live.spec-232048.log`,
`stage-4-gate-evidence/zz-final-visual.live.spec-232234.log`.

- **«Проекты в удалении», запланировано:** `stage-4-gate-evidence/shots/deleting-scheduled-390-dark.png` (остальные
  три `deleting-scheduled-*` — снимок не сохранён). Текст «Удаление
  запланировано. Отменить удаление можно до … UTC.» и ссылка «Настройки проекта: {имя}». Имя из 100 символов без
  пробелов переносится, горизонтальной прокрутки нет (ширина записи 358 px на 390, 1168 px на 1440).
  Фокус с клавиатуры на ссылке — сплошная обводка 2 px (`deleting-focus-1440-light.png` — снимок не сохранён).
- **Нет проектов в удалении:** раздела нет, промежутка нет (`stage-4-gate-evidence/shots/g1-02-projects-no-deletions.png`).
- **После fence, проект:** `stage-4-gate-evidence/shots/deleting-fenced-project-390-light.png` (остальные три —
  снимок не сохранён) — проект demo с именем из 100
  символов (его запрос удаления был сделан раньше, fence — break-glass в окне): «Удаляется. Отменить удаление уже
  нельзя.», ссылки в записи нет, горизонтальной прокрутки нет (`stage-4-gate-evidence/demo-fenced-shoot.json`).
- **После fence, организация:** `stage-4-gate-evidence/shots/deleting-fenced-390-light.png` (остальные три — снимок
  не сохранён; замеры — `stage-4-gate-evidence/fenced-shots.json`) — организация клиента: баннер
  «Организация удаляется. Отменить удаление уже нельзя.», раздела «Проекты в удалении» нет, на месте портфеля —
  «Отчёт сейчас недоступен. Не удалось загрузить данные.» (Н-11).
- **Медленная загрузка, сборка `fc7d5ba80`:** обзор `slow-overview-{390,1440}-{light,dark}.png` (снимок не
  сохранён) — шесть резервных строк
  по 20 px, подсказка одна; на 390 текст переносился, строка росла до 40 px. Диалог смены тарифа
  `stage-4-gate-evidence/shots/slow-plan-dialog-390-light.png` (остальные три — снимок не сохранён) — на обеих
  ширинах 20 → 40 px (Н-9).
- **Медленная загрузка, повторная съёмка с исправленным файлом** (ответы API задержаны на 9 с; замер через 3 с и
  после появления подсказки; `stage-4-gate-evidence/fixed-hint-screens.json`, `stage-4-gate-evidence/fixed-hint-dialog.json`;
  снимки `stage-4-gate-evidence/shots/fixed-overview-390-light.png`,
  `stage-4-gate-evidence/shots/fixed-plan-dialog-390-dark.png`, остальные 12 `fixed-*` — снимок не сохранён):

  | Экран | Ширина | Тема | Строки до / после, px | Подсказок с текстом | Строк текста | Сдвиг ниже подсказки |
  |---|---|---|---|---|---|---|
  | обзор | 390, 1440 | светлая, тёмная | 6×20 / 6×20 | 1 | 1 | 0 px, 0 элементов |
  | диалог смены тарифа | 390, 1440 | светлая, тёмная | 20 / 20 | 1 | 1 | 0 px |
  | аудит | 390 | светлая, тёмная | 20 / 20 | 1 | 1 | 0 px |
  | экспорты | 390 | светлая, тёмная | 20 / 20 | 1 | 1 | 0 px |
  | realtime | 390 | светлая, тёмная | 20 / 20 | 1 | 1 | 0 px |

  Все 14 снимков: «Загрузка идёт дольше обычного.» в одну строку, ничего ниже не сдвинулось. Для диалога demo org
  получила fake-подписку `paid_100k`.
- **Повторный вход** (клиент G1, 19.12 23:46, `fc7d5ba80`, `stage-4-gate-evidence/zz-customer-5.live.spec-234643.log`,
  тест прошёл): сессия сброшена на «Воронках», переход в «Цели» → `/login?next=<страница целей>` → после входа та
  же страница (`stage-4-gate-evidence/shots/relogin-login-page-1440-light.png`, `stage-4-gate-evidence/shots/relogin-returned-1440-light.png`).
- **`/login?next=/.//evil.example`** — что запускалось и когда:
  - 19.12 23:20, `fc7d5ba80`, demo owner (`stage-4-gate-evidence/zz-final-visual.live.spec-232048.log`, строки 69–93):
    тест упал. Вход прошёл, проверка origin (стенд) прошла, а упала проверка пути: ожидался `/` или
    `/o/<org>/projects`, получена страница целей того же стенда (её тест перед этим открывал для повторного
    входа в том же тесте). Чужого хоста в итоговом адресе нет, но почему путь — страница целей, причина не
    установлена: запросы и промежуточные переходы этот запуск не записывал.
  - 19.12 23:22, `fc7d5ba80`, demo owner, новый контекст (`stage-4-gate-evidence/zz-final-visual.live.spec-232234.log`,
    строки 17–51): тест упал — после «Войти» страница осталась на `/login`. Вероятная причина — лимит входов demo
    owner (10 за 10 мин, в 23:22 получен 429; спека входила ещё и в global setup); ответ формы в лог не записан, так
    что точно причина не установлена. Этот запуск о перенаправлении ничего не показал.
  - 19.12 23:46, `fc7d5ba80`, клиент G1 (`stage-4-gate-evidence/zz-customer-5.live.spec-234643.log`, тест прошёл):
    переходы `/login?next=/.//evil.example` → `/` → `/o/<org>/projects` стенда, ни одного перехода на
    `evil.example`; снимок `stage-4-gate-evidence/shots/hostile-next-landing-1440-light.png`. Запросы (не только
    переходы) этот тест не записывал.
  - **Повтор 20.12 02:25, `7f22c6c58`** (`stage-4-gate-evidence/hostile-next-rerun.log`, снимок
    `stage-4-gate-evidence/shots/hostile-next-rerun-1440-light.png`; спека — временный файл, не коммитится): ровно
    один вход demo owner (global setup отключён), все запросы контекста записаны по хосту. Форма
    `/login?next=/.//evil.example` с отправкой: `GET /login` 200 → `GET /` 200 → `/o/<org>/projects` стенда
    (origin `https://app.metrilark.localhost:65188`), API отчёта и проектов 200. Формы `next=//evil.example` и
    `next=https://evil.example/` открыты при уже открытой сессии, без отправки формы (второго входа нет): через 3 с
    обе остались на `/login` стенда. Хосты всех запросов — только `app.metrilark.localhost:65188`; запросов к
    `evil.example` 0. Тест прошёл. Отправка формы с этими двумя видами `next` на стенде не проверялась; их
    разбор покрыт юнит-тестами `frontend/tests/unit/return-address.test.ts` и `return-address-output.test.ts`.

### Вспомогательные запуски, которые падали до зелёного

Временные спеки прохода (`zz-*`, не коммитятся) падали несколько раз; результат в отчёте опирается на более поздний
запуск, указанный ниже.

- `stage-4-gate-evidence/zz-customer-1.live.spec-232613.log` и `…-233702.log` (19.12 23:26 и 23:37): регистрация
  клиента — «Проверьте почту» не появилось. Лимит стенда: 5 писем регистрации в час были израсходованы к 23:26
  (раздел «Расход бюджетов»). Не дефект продукта. Результат — `stage-4-gate-evidence/zz-customer-1.live.spec-234305.log`
  (после сброса лимита, прошёл).
- `stage-4-gate-evidence/zz-customer-3.live.spec-234346.log` (23:43): после создания цели «Регистрация» в отчёте за
  60 с не появилось 2 достижения. Это и есть случай Н-8 (продукт; причина не установлена, см. Н-8). Результат шага —
  `stage-4-gate-evidence/zz-customer-3.live.spec-234545.log` (свежая загрузка экрана, прошёл).
- `stage-4-gate-evidence/zz-final-visual.live.spec-232048.log` (23:20), 3 из 4 упали:
  - 15a — тест искал текст «Отмена доступна до…», а в разделе «Проекты в удалении» текст «Удаление запланировано.
    Отменить удаление можно до … UTC.» — ошибка теста. Результат — 15a в
    `stage-4-gate-evidence/zz-final-visual.live.spec-232234.log` (прошёл).
  - 15c — кнопка выбора тарифа на `/billing/plan` demo org не нашлась за 30 с; причина не установлена (вероятно, у
    demo org тогда не было подписки — fake-подписку она получила только 20.12). Результат по диалогу на
    `fc7d5ba80` — `stage-4-gate-evidence/zz-customer-4.live.spec-234559.log` (клиент с подпиской, прошёл), после
    исправления — `stage-4-gate-evidence/fixed-hint-dialog.json`.
  - 15d — см. выше (`/login?next=/.//evil.example`).
- `stage-4-gate-evidence/zz-final-visual.live.spec-232234.log` (23:22): 15d-2 упал на `/login` — вероятно, лимит
  входов demo owner (429 в 23:22); точно не установлено. Результат по враждебному `next` — запуски 23:46 и 20.12
  02:25 (выше).
- `stage-4-gate-evidence/gate-context-4.live.spec-224701.log` и `…-020205.log` — разобраны в Н-7 и шаге 28.

## Находки

**Н-7 (minor, дефект теста; ожидание исправлено коммитом в `t/4-10-final`; целиком тест зелёным не был).**
`gate-context-4.live.spec.ts`, тест «нулевой трафик + отмена» ждал «Удаление отменено.» в строке проекта после отмены.
Шаги: проект в удалении → «Проекты в удалении» → настройки → «Отменить удаление».
Ожидалось (в тесте): сообщение «Удаление отменено.». Фактически: проект снова `active`, список настроек показывает блок
удаления только для не-`active` (`frontend/src/components/settings/project-list.tsx:65`), в строке снова «Удалить
проект». `billing.live.spec.ts` после той же отмены ждёт именно «Удалить проект». Поведение продукта то же в проходе
клиента (`g1-17`). Изменение теста: проверка текста заменена на проверку кнопки «Удалить проект». Повтор 20.12 в
02:02 UTC на `7f22c6c58` (шаг 28, `stage-4-gate-evidence/gate-context-4.live.spec-020205.log`): 5 из 6; этот тест упал на следующем шаге —
повторный запрос удаления проекта получил 429 `deletion_rate_limited` (demo org: 5 запросов за скользящие 24 ч).
Исправленная проверка стоит раньше и выполнилась, но в логе видна только строка падения, а не прошедшая проверка;
целиком тест зелёным не был ни разу.

**Н-10 (major, продукт, слой очистки control plane). Удаление организации, которая отправляла приглашения, не
доходит до `deleted`.**
Шаги: организация клиента → приглашение в команду (письмо ушло) → запрос удаления организации →
`live_stack.py deletion-run --organization …` в окне ClickHouse.
Ожидалось: очистка организации → `deleting.verifying` → `deleted`. Фактически: `deleting.purging`, неудачные попытки с
`last_error = deletion_runner_database` (1 на 01:10 UTC по `stage-4-gate-evidence/window-steps.log:17`; 2 перед
перезапуском — по выводу сессии, файла нет); в логе control-pg: `update or delete on table "invitation" violates RESTRICT
setting of foreign key constraint "notification_outbox_invitation_id_fkey"` на `/*cp:runner_purge_invitation*/`.
Механизм: `notification_outbox.invitation_id` и `one_time_token.invitation_id` — `ON DELETE RESTRICT`
(`migrations/postgres/202611130001_cp_schema.up.sql:463`, `:489`); PostgreSQL отвечает на это SQLSTATE `23001`
`restrict_violation` (проверено на стенде в транзакции с откатом). Обработчик `invitations()`
(`crates/storage/src/deletion_runner/cp_purge.rs:103`) ловит только `is_foreign_key_violation()` — в sqlx это `23503`
(`sqlx-postgres-0.9.1/src/error.rs:218`, `:242`). Поэтому задуманная ветка `InvitationsReferenced` → `Pending`
(`crates/processing/src/deletion/purge.rs:124`) не срабатывает: каждая попытка — ошибка БД, после 5 попыток
(`MAX_ATTEMPTS`, `crates/storage/src/deletion_runner/jobs.rs:9`) — `deletion_job_attempts_exhausted`. Даже с верным
кодом ошибки работа ждала бы уборщика: строки outbox уходят через 48 ч после отправки, токен — через 7 суток после
погашения (`crates/storage/src/janitor.rs:257-259`), а `live_purge_deadline` у этой задачи — 48 ч после fence.
Попадёт любой клиент, который удаляет организацию в течение 7 суток после приглашения коллеги. Код продукта в этом
тикете не менялся.
Исправление (`7f22c6c58`, тикет 4-06): миграция `202612200002` — функция `invitation_mail_purge` (EXECUTE только у
`cp_deletion_runner`), очистка организации сама удаляет письма и токены приглашений; `23001` обрабатывается как
`23503`; исчерпанная задача повторяется раз в 24 ч и первый раз сразу после старта воркера. На стенде (шаги 23, 25):
застрявшая org дошла до `deleted` на первом тике новой сборки, новая org с принятым и отозванным приглашениями (у обоих
письмо и токен) — за 4 мин 23 с после fence без единой ошибки. **Закрыта.**

**Н-8 (minor) — не воспроизведено.** В проходе клиента отчёт по целям 60 с показывал «В проекте пока нет целей.» после
создания цели в диалоге, после перезагрузки — цель с 2 достижениями (`g1-07a`, `g1-07`); сетевого лога у того запуска
нет. Три диагностических повтора с записью сети: проект demo (UTC) и два новых проекта в Europe/Kyiv, когда местная
дата впереди UTC (`stage-4-gate-evidence/n8-network.json`, `stage-4-gate-evidence/n8-kyiv-1-network.json`, `stage-4-gate-evidence/n8-kyiv-2-network.json`; снимки
`n8-*.png` — снимок не сохранён). Во всех трёх второй `GET …/reports/goals` уходит сразу после `201` создания и отвечает `200` с новой
целью; строка цели на экране через 323, 822 и 314 мс. Причина исходного случая неизвестна; повторный запрос отчёта
после создания закреплён тестами в `de4b315d2` (`goal-create-refresh.test.tsx`, `goal-report-refresh.test.tsx`).

**Н-9 (minor, вёрстка; исправлено в `de4b315d2`). Резервной строки 20 px не хватало, когда подсказка переносилась.**
Шаги: задержать ответ API больше 5 с → обзор на 390 px или диалог смены тарифа на 390/1440 px.
Было на `fc7d5ba80`: строка растёт с 20 до 40 px, содержимое ниже сдвигается на 20 px. После `de4b315d2` (короткий текст
«Загрузка идёт дольше обычного.», `leading-5`): на обзоре, в диалоге, на аудите, экспортах и realtime — строка 20 px,
текст в одну строку, сдвиг 0 px (таблица в «Визуальной проверке»).

**Н-11 (minor, продукт). Страница проектов организации после fence показывает ошибку отчёта.**
Шаги: организация в `deleting.purging` → «Проекты». Фактически: под баннером «Организация удаляется…» — «Отчёт сейчас
недоступен. Не удалось загрузить данные.» с кнопкой «Повторить» (`stage-4-gate-evidence/shots/deleting-fenced-390-light.png`). Ожидалось: состояние
удаления без сообщения об ошибке. Там же: в ссылке «Настройки проекта: {имя}» на 390 px пробел после двоеточия не
виден («Настройки проекта:Подключение 39bd1d40», `stage-4-gate-evidence/shots/deleting-fenced-project-390-light.png`) — косметика.
Исправлено в `7f22c6c58`: после fence на «Проектах» одна строка «Проекты и отчёты организации удаляются и больше
недоступны.», блока ошибки нет (`stage-4-gate-evidence/shots/fresh-fenced-owner-1440-dark.png`,
`stage-4-gate-evidence/shots/fresh-fenced-member-390-light.png`). Косметика ссылки на новой сборке не пересматривалась.

**Н-12 (minor, текст).** Организация в `deleting.scheduled`, участник (не владелец) → «Проекты». Баннер говорит
«Отменить удаление можно до 27 декабря 2026 г. в 02:01 UTC.», а строка под ним — «Отменить удаление может владелец
организации.» (`stage-4-gate-evidence/shots/fresh-scheduled-member-390-light.png`). Участник отменить не может; баннеру стоит говорить то же, что
строке. Не блокирует.

**Н-13 (minor, для 5-04).** Организация в `deleted`, её бывший владелец или участник → «Проекты». Под заголовком —
выбор периода и среды портфеля, строка «Нет доступа к этой организации.» и ниже красный блок ошибки с тем же текстом
и кнопкой «Повторить» (`stage-4-gate-evidence/shots/fresh-deleted-owner-390-light.png`). Состояние постоянное: повтор не может удаться, а
текст показан дважды. Ожидалось: одно спокойное сообщение без «Повторить» и без элементов отчёта. Это не Н-12: Н-12 —
текст баннера у запланированного удаления, Н-13 — экран после удаления.

**Н-3 (info).** На 10 млн портфель отвечает 503 на все 20 запросов (в сухом прогоне — на 20–30 %). По контракту
допустимо.

Находки сухого прогона: Н-1 (раздел «Проекты в удалении») подтверждена вживую; Н-2 (рычаг break-glass) — работает в
окне, пароль снимается; Н-4 и Н-5 (тесты) — спеки зелёные; Н-6 (общий лимит удалений demo org) — подтверждён.

Наблюдение без вывода: в логе воркера 11 предупреждений `unknown_project_id` в 23:59:12 — события нового проекта в
первую секунду после создания (диагностика Н-8); отчёты по этому проекту потом показывали их.

## Расход бюджетов

- Входы: demo owner — по одному на global setup каждой спеки и на step-up; лимит 10 за 10 мин сработал один раз
  (23:22, визуальная проверка; повторили клиентом). Клиент G1: 2 входа (повторный вход и `next`) плюс step-up.
- Письма регистрации: 5 из 5 в час к 23:26 (bootstrap, посторонний матрицы, `stand_billing`, `auth-management`,
  `billing`); регистрация клиента ждала сброса до 23:43 (одна попытка получила «Повторить можно через 5 мин»).
- Удаления проектов demo org (запросы): 4 из 5 за сутки; break-glass в окне запросов не тратит. Повтор
  `gate-context-4` (нужно 2) в эти сутки невозможен.
- Окно 20.12: входы — матрица 2, повторная съёмка 1 (demo owner), диагностика Н-8 — 2; письма регистрации 1
  (матрица); приглашения 2 (матрица); fake-подписка demo org 1.
- Приглашения: матрица 2+2, клиент 1; экспорты: спека 3+, клиент 1.
- Шаги 23–28 (02:00–02:07): входы — `start` (bootstrap demo owner) 1, матрица 2, global setup `gate-context-4` 1 и
  снимка demo 1, step-up в `gate-context-4` — возможно 1; у новой org входов паролем нет. Письма регистрации 2 за час
  (новый владелец, посторонний матрицы). Приглашения: новая org 2, demo org 2 (матрица) + 1 (`gate-context-4`).
  Запросы удаления проектов demo org: 5 из 5 за скользящие 24 ч (освобождение в 22:47 UTC 20.12). Экспорты 0.
- Повтор враждебного `next` (20.12 02:25): 1 вход demo owner, global setup отключён.

## Остатки на стенде

В demo: «Gate cancel 2c844f77» (активен после отмены), два проекта спек в `deleting.scheduled`, проект с длинным
именем — в очистке после break-glass; цели «N8 mxv2rxx4», два проекта «N8 Kyiv …»; demo org на fake-подписке
`paid_100k`. Org «Gate foreign …» ×2 (посторонние матрицы); org «Portfolio load …» (100 проектов, 10 млн строк);
org клиента `org_01ma8b056zfp58v29t045g8cc5` и org «Удаляемая 0b2e5918» — `deleted`; ещё один «Gate cancel …» в demo
(активен после отмены, шаг 28). Всё синтетическое. Стенд работает на сборке `7f22c6c58` (`stop`/`start` 20.12
01:56–01:57 на том же каталоге состояния).

## Break-glass: если рычаг упал

Если рычаг упал на `kill -9`: снять пароль `cp_operator_cli` на control-pg этого стенда (имя контейнера —
`METRILARK_LIVE_PG_CONTAINER` в `<state>/live/stack.env`):
`docker --context default exec -i <контейнер> psql -X -U postgres -d metrilark -c "ALTER ROLE cp_operator_cli PASSWORD NULL VALID UNTIL 'infinity';"`.

## Что не проверено и почему

- Шаги 1–20 и визуальная проверка шага 15 на сборке `7f22c6c58` не перезапускались; их результат — на `fc7d5ba80`.
- `gate-context-4` на `7f22c6c58`: тест «нулевой трафик + отмена» не дошёл до конца (последний запрос — 429 лимита
  удалений demo org); полностью зелёного запуска после исправления Н-7 нет.
- Приглашение, ожидающее принятия в момент fence: запрос удаления организации отзывает его, так что на стенде
  очищалось отозванное приглашение (с письмом и токеном), а не `pending`.
- Изменение повтора в воркере удаления (исчерпанная задача — раз в 24 ч и сразу после старта) сделано после шагов
  1–20. На стенде эта ветка не срабатывала ни разу: у задачи org клиента неудачных попыток было меньше 5 (1 по
  сохранённому журналу шагов, 2 по выводу сессии перед перезапуском), её повтор после старта —
  обычный сброс ожидания в памяти. Ни ежесуточный повтор, ни повтор исчерпанной задачи после старта не наблюдались.
- Браузеры: только Chromium (Playwright); Safari и Firefox не проверялись. Экранный диктор не проверялся.
- Пункты 4-01…4-05 по отдельности, буллет за буллетом, не проходились — только через пункты G1–G11 выше.
- Строк в логе воркера о повторе нет — переход виден только по `deletion_job` и аудиту.
- Новая org проектов не имела: ClickHouse по ней пустой с самого начала; строки ClickHouse проверены на org клиента.
- Причина исходного случая Н-8: сетевого лога того запуска нет, три повтора его не дали.
- Повторная съёмка подсказки шла на frontend `fc7d5ba80` + один файл из `de4b315d2`; на собранном целиком
  `7f22c6c58` подсказка не пересъёмывалась.
- G4: живые проверки подписи, повтора, перестановки и потери вебхука и сверки — инструмента на стенде нет, есть только
  тесты API (не запускались в этом прогоне).
- `metrilark restore verify` против стенда — нужен полный журнал и сессия restore drill.
- Failover/rejoin (пакет C): команды приняты только на имитации пары узлов; пробный прогон не трогает SSH-узлы, пока
  шаг узла не сообщит окружение (`node_environment_undeclared`).
- Restore drill: живой прогон (три стенда, 45–60 мин) передан тикету полного CI этапа 5; предусловия среза S23c (4-07).
- Сквозные тесты удаления 4-06 запускал только их автор.
- Нет живого теста, где настоящий цикл обработки идёт по событиям удалённого проекта; только unit-тесты.
- Ограничения BB (логин репликации, R-14) и OPWG (адрес оператора в WireGuard, 6-01); `control_plane_replica_lag`
  горит постоянно, пока реплика не подключена.
- Настоящий sshd, ключ с forced-command и скрипт установки хоста не проверялись (этап 6).
- Цифры `portfolio_load.py` сняты на ноутбуке разработчика.

---

## ВЕРДИКТ (предложение)

По условиям карточки 4-10 «Готово, когда» (`docs/backlog/stage-4.md`):

| Условие | Выполнено? |
|---|---|
| Новый клиент прошёл путь регистрация → проект → подключение → отчёты → подписка (fake) → экспорт → удаление | да: путь — на `fc7d5ba80`, удаление организации завершено на `7f22c6c58` (шаг 23) |
| Блокирующих находок нет | да, кроме оговорок ниже: Н-10 закрыта и подтверждена на стенде; Н-11 и Н-9 исправлены; Н-7 — тест (целиком зелёным не прогнан); Н-12 и Н-13 — minor; Н-8 не воспроизведено |
| `/v1/orgs/{org}/…`: чужая, несуществующая, удалённая org → одинаковый 403 `not_member` | да: 537/0/0 с удалённой org (шаг 24) |
| Удаление через break-glass `deletion run --now`; отмена в окне до fence отдельно | да: отмена — дважды; break-glass для двух проектов и двух организаций, пароль снят, аудит есть; проект — `deleted` за 13 мин 23 с, новая org — за 4 мин 23 с |
| Проверка «Оплаты» (G-27) | да на стенде для оплаты, отказа, повторного возврата, смены тарифа; повтор, перестановка, сверка — только тестами API |
| Gate frontend: E2E на staging API, потеря прав, нулевой трафик, повторный checkout return, враждебные строки; экспорт, реестр, аудит через кабинет | да, кроме теста отмены удаления проекта в `gate-context-4` (полностью зелёным не прогнан) |
| Нагрузка портфеля: p95 на 1 / 5 / 10 млн, порог 503 | да: 503 только на 10 млн |
| Контекст frontend | да, кроме теста отмены удаления проекта (полностью зелёным не прогнан) |

Предложение: гейт закрыть. Условие прошлого предложения выполнено на `7f22c6c58`: Н-10 исправлена, две организации с
отправленными приглашениями дошли до `deleted` через break-glass в окне, шаг 21 повторён на удалённой org (537/0/0).
Оговорки: шаги 1–20 шли на `fc7d5ba80` и на новой сборке не повторялись, а после них изменены повтор задач воркера
удаления и очистка приглашений (см. «Какая сборка у какого шага»); `gate-context-4` после Н-7 полностью зелёным не
прогнан из-за лимита удалений demo org — повторить после 22:47 UTC 20.12; Н-12, Н-13 и косметику ссылки (Н-11)
исправить отдельно (5-04); ограничения из списка выше остаются.
