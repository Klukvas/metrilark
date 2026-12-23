# Frontend: кабинет Metrilark

Next.js 16 App Router: каркас, AppShell и дизайн-токены из тикета 1-07. Экраны отчётов строит 1-08, auth и управление организацией — 1-09.

## Что нужно

| Инструмент | Версия |
| --- | --- |
| Node.js | 24 LTS |
| pnpm | 12.18.0, поле `packageManager`; ставится через `corepack` |

## Команды

| Команда | Что делает |
| --- | --- |
| `pnpm install --frozen-lockfile` | Зависимости строго по lockfile |
| `pnpm dev` | Dev-сервер на `:3000`; данные — только через Caddy и Rust, своих `/api` у Next нет |
| `pnpm lint` | ESLint с typed-правилами и запретами безопасности |
| `pnpm typecheck` | `tsc --noEmit` |
| `pnpm test` | Vitest: контраст токенов, состояние URL, CSP, CSRF, кеш и «ответы в обратном порядке» |
| `pnpm build` | Обычная production-сборка (`output: standalone`); в конце проверяет, что в ней нет мок-транспорта и данных fixtures |
| `pnpm start` | Standalone-сервер на `:3000`: дописывает статику рядом с `server.js` и запускает его |
| `pnpm check:bundle` | Только проверка сборки на моки, без пересборки |
| `pnpm build:mock` | Мок-сборка: API отвечает из `docs/contracts/fixtures` |
| `pnpm e2e` | После `pnpm build:mock`: Playwright-gate CSP, сценарии сессии и axe на standalone-сервере (`METRILARK_ENV=test`) |
| `pnpm e2e:strict-style` | Совместимый псевдоним gate: строгий `style-src` теперь применяется по умолчанию (1-08) |
| `pnpm gen:api` | Перегенерировать типы клиента из `docs/contracts/api.openapi.yaml` |
| `pnpm gen:api:check` | Типы клиента совпадают с контрактом |
| `pnpm sdk:sync` | Записать в `src/lib/integration/sdk-release.ts` версию, путь и SRI собранного `sdk/browser` (`pnpm build` в `sdk/browser`) и версию `sdk/server-ts` |
| `pnpm sdk:check` | Сниппеты подключения называют собранный SDK; запускается в шаге CI `sdk-browser` после его сборки |

Порядок для CI: `lint`, `typecheck`, `test`, `gen:api:check`, `build`, `build:mock`, `e2e`. Chromium для Playwright ставится один раз: `pnpm exec playwright install chromium`.

## Как устроено

- **Контракт.** Типы клиента генерирует openapi-typescript из `docs/contracts/api.openapi.yaml` в `src/lib/api/schema.gen.ts`. Этот файл не правится руками. Рантайм — openapi-fetch.
- **CSP.** `src/proxy.ts` ставит политику ADR-0010 §5 с новым nonce на каждый запрос, `Cache-Control: private, no-store` и `Referrer-Policy: no-referrer` на страницах с токеном во фрагменте. Next сам проставляет nonce своим скриптам. Отчётов о нарушениях нет: вместо них Playwright-gate.
- **CSRF.** fetch-обёртка (`src/lib/api/csrf-fetch.ts`) добавляет `X-CSRF-Token` к небезопасным методам. На 403 `csrf_invalid` она один раз перечитывает `/api/session` и повторяет запрос.
- **Сессия.** Только в зоне входа (`/` и `/o/...`) `GET /api/session` опрашивается раз в 30 с, пока вкладка видима, и на focus. Публичные страницы (`/login` и будущие `/recover`, `/invite`) сессию не опрашивают, иначе 401 отправлял бы `/login` на `/login`. На 401 и 403 `not_member` — в запросе или в мутации — и на смену `authz_version` кеш очищается и страница уходит. Остальные вкладки узнают об этом через BroadcastChannel (ADR-0003 п. 6). Страница, восстановленная из bfcache, перезагружается.
- **Кеш.** Ключ react-query содержит организацию, проект, среду, операцию и все параметры запроса: период, timezone, сравнение, метрику, интервал и фильтры. Прежний результат с пометкой «Обновляется» остаётся на экране только при смене фильтра; любая другая смена показывает загрузку. Запрос отчёта ждёт, пока известна timezone проекта. Любой сброс данных продвигает поколение (`CacheEpoch`): ответ старого поколения в кеш не попадает. Смена организации — полная загрузка страницы, поэтому прежний кеш, кеш роутера и незавершённые запросы исчезают целиком.
- **URL.** Среда, период, сравнение и фильтры живут в query и разбираются в `src/lib/url/report-state.ts`. Неверные значения заменяются значениями по умолчанию, фильтры сортируются, адрес нормализуется через `replace`.
- **Тема.** Хранится в cookie `__Host-mlk_theme`. Сервер сам ставит класс на `<html>`, поэтому inline-скрипта нет. Режим «как в системе» работает через `prefers-color-scheme`.
- **Шрифт.** Manrope из npm (`@fontsource-variable/manrope`) через `next/font/local`, отдаётся с нашего origin.
- **Моки.** `METRILARK_MOCK_API=1` при сборке включает мок-транспорт: он отвечает из fixtures и типизированных моков сессии, организаций и проектов. В обычной сборке модуль подменён заглушкой, и `check:bundle` это проверяет. Мок-сборка стартует только с `METRILARK_ENV=development` или `test` (`src/instrumentation.ts`); с любым другим значением или без переменной процесс останавливается. Cookie `mlk_mock_session=none` переводит мок в режим «нет сессии» (все ответы 401).

## Запреты, которые держит lint

Server Actions, `use cache`, мутирующие Route Handlers, любые `NEXT_PUBLIC_*`, `dangerouslySetInnerHTML`, `javascript:`-URL. Структурный тест (`tests/unit/app-inventory.test.ts`) дополнительно требует, чтобы под `src/app/api` не было маршрутов.

## Переключатели и доступность

Организация и проект выбираются из раскрывающегося списка ссылок, а не через `<select>`: переход происходит только по выбору ссылки, стрелки ничего не переключают (WCAG 3.2.2). На ширине меньше 768 px боковая панель становится выдвижным меню: Escape и выбор ссылки закрывают его и возвращают фокус на кнопку, расширение окна тоже закрывает. Пока меню открыто, `main` помечен `inert`. В начале страницы есть ссылка «К содержимому».

## Проверки до реализации (ADR-0009, ADR-0010)

| Проверка | Результат |
| --- | --- |
| Next 16 ставит nonce своим скриптам через CSP из `proxy.ts` | Да: у каждого `<script>` в HTML сервера стоит nonce этого запроса. Чанки, которые Next догружает в браузере, проходят по `'strict-dynamic'` без nonce. Проверено gate'ом на standalone-сборке |
| TypeScript 7 с typescript-eslint и плагином Next | Нет: typescript-eslint 8.72 требует `typescript <6.1`, а у `typescript@7` нет классического JS API (только `version` и `unstable/*`). Консилиум 1-07 выбрал TS 6.0.3 целиком |
| Строгий `style-src 'self' 'nonce-…'` + `style-src-attr 'unsafe-inline'` | На каркасе gate зелёный: 12 из 12, ноль нарушений. Эталонных экранов ещё нет (1-08), поэтому базовая политика `'unsafe-inline'` пока остаётся. Пробу надо повторить на экранах 1-08 |
| Имена настроек pnpm 12 | `minimumReleaseAge` (минуты), `minimumReleaseAgeStrict`, `minimumReleaseAgeExclude`, `allowBuilds` в `pnpm-workspace.yaml` |


## Auth и управление (1-09)

Регистрация начинается с email; пароль задаётся после перехода по письму. Страницы `/confirm-email`, `/recover`, `/invite`, `/confirm-email-change` забирают `#t=…` локально, сразу очищают фрагмент адреса и отправляют токен только по нажатию. Step-up просит текущий пароль и предлагает явно повторить исходное действие. После 503/429 кнопка ждёт `Retry-After`; автоматической повторной мутации нет. Повторная отправка формы во время запроса заблокирована.

В `/account` находятся профиль, пароль, смена email, сессии и удаление аккаунта. Управление организацией: `/organizations/new`, `/o/<org>/settings`, `/o/<org>/team`, `/o/<org>/manage-projects`, `/o/<org>/p/<project>/settings`. `insufficient_role` показывает ошибку прав, сохраняя контекст страницы. Приглашения показывают адрес получателя и статус доставки «В очереди». Секрет backend key доступен только в открытом диалоге выпуска; после закрытия остаются префикс и последние четыре символа.

Мок-транспорт сохраняет состояние в `sessionStorage` только мок-сборки: регистрация, организация, проект, ключ, приглашение и принятие работают после полной навигации. Cookie `mlk_auth_scenario` включает проверяемые варианты `insufficient_role`, `reauth_required`, `unavailable_once` (первый запрос 503 с `Retry-After: 1`) и `slow`. Мок-письма доступны тестам в `mlk_mock_mail`; обычная сборка исключает весь транспорт через существующий alias и проверку `check:bundle`.

`pnpm e2e:live` — отдельный opt-in прогон через настоящий Caddy/Rust и Mailpit. В CI он входит отдельным шагом `live-e2e` после `frontend` (на macOS; Linux — тикет 5-04), со своим стеком и обязательной очисткой. Подробности — в [корневом README](../README.md). Конфигурация Playwright сама стек не запускает. По умолчанию адрес кабинета `https://app.metrilark.localhost:8443`, Mailpit — `http://127.0.0.1:8025`; переопределения: `METRILARK_LIVE_BASE_URL`, `METRILARK_LIVE_MAILPIT_URL`. Local CA принимается только тестовым браузером. Прогон создаёт уникальные адреса `@example.com` и новые данные в локальном API; общую почту Mailpit не удаляет. Тест читает письма по HTTP и открывает ссылки с `#t=…`, а подтверждение делает кнопкой. Шаги основного пути общие для mock и live (`e2e-shared/auth-management-flow.ts`); обычный `pnpm e2e` не обнаруживает live-файлы. Проверка списка без запуска: `pnpm exec playwright test --config playwright.live.config.ts --list`.

Семь новых screenshot-ожиданий: login/team/keys в светлой и тёмной теме на desktop и команда в светлой теме при 390×844 — находятся отдельно в `e2e/auth-management-screens.spec.ts`; эталоны создаются отдельным согласованным действием, обычные прогоны их не записывают.

Для ручного запуска из корня worktree используется `scripts/dev/live_stack.py` (Python stdlib). По умолчанию `up` собирает API и обычный Next; `--no-build` повторно использует готовые сборки. Мок-сборка для live не подходит.

```bash
python3 -I scripts/dev/live_stack.py up --repo . --frontend frontend --state-dir target/live-manual
set -a
source target/live-manual/stack.env
set +a
(cd frontend && pnpm e2e:live)
python3 -I scripts/dev/live_stack.py status --state-dir target/live-manual
python3 -I scripts/dev/live_stack.py down --state-dir target/live-manual
```

`--state-dir` также задаётся через `METRILARK_LIVE_STATE_DIR`; если каталог не указан, `up` создаёт уникальный каталог в `TMPDIR` и печатает его путь. Для `status` и `down` передайте тот же каталог. `stack.env` содержит `METRILARK_LIVE_BASE_URL` и `METRILARK_LIVE_MAILPIT_URL`, остальные значения описывают только этот запуск. `up` очищает частично запущенный стек при ошибке и SIGINT/SIGTERM; после успешного запуска вручную вызовите `down`. Повторный `down` безопасен; повреждённое или недоступное состояние сохраняется с предупреждением, не используется для удаления ресурсов и даёт ненулевой код выхода. Удаляются только контейнеры с точной меткой запуска, процессы с проверенными PID, временем старта и командой, собственные анонимные тома и файлы. Чужие файлы в каталоге состояния сохраняются. Успешный `down` удаляет логи API/Next; для сохранения диагностики вызовите `down --keep-logs` с тем же `--state-dir`: до удаления контейнеров он сохраняет stdout/stderr каждого собственного контейнера в `logs/` и печатает путь. Ошибка `up` автоматически включает этот режим; шаг CI включает его при ошибке или прерывании прогона. Сохранённые логи переживают повторный `down`; после разбора их можно удалить вручную. Docker сам выделяет loopback-порты, затем скрипт проверяет их на пересечение с dev/CI-набором; на выделение допустимых портов отводится всего не более трёх попыток. API и Next повторяют запуск на новых портах не более трёх попыток и только при подтверждённом конфликте привязки до readiness. Origin API и HTTPS-суффикс Caddy используют фактический опубликованный порт. Для подготовки браузера один раз выполните `cd frontend && pnpm exec playwright install chromium`.
