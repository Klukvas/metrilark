# Эталонные экраны 1-08

Портфель, обзор проекта и «Подключение и диагностика» (`/integration`) используют существующий shell, Manrope и семантические токены. Это DTO-эталоны, временно заменяющие O-11 до решения владельца; одобрение визуального направления самим владельцем не заявляется. Backend, реальная авторизация, публикация SDK и выдача диагностических токенов в 1-08 не реализуются.

**Данные и границы.** Общие JSON в [fixtures/dto](../contracts/fixtures/dto/) остаются неизменными. Типизированные локальные дополнения находятся в [frontend/fixtures/dto](../../frontend/fixtures/dto/), схемы — из OpenAPI; эти же входы использует [Storybook](../../frontend/stories/reference.stories.tsx). Метаданные показывают timezone и первый аналитический день. `null`/`data_gaps` означают недоступность, а не ноль; различаются нулевая и неполная база сравнения. Диагностика показывает семь контрактных статусов, отдельные `active_checks` и только доступные в DTO счётчики за 24 часа.

Портфель с 4-02 S4 работает на семантике карточки [4-02](../backlog/stage-4.md#4-02-frontend-портфель-события-цели-воронки) (решение координатора 2026-12-10, 4-12, находка Q-5): пресет считается по календарю браузера, портфель — один запрос `getPortfolioReport` на эти даты, каждый проект читает их в своём timezone; проект, у которого сутки ещё не начались, показывает это вместо нулей; при `period_in_future` пресет сдвигается на предыдущие сутки с объяснением. Мок-сборка отвечает на любые даты (`src/mocks/portfolio.ts`), эталоны портфеля сняты в браузере Europe/Kyiv с часами `2026-11-11T23:30:00Z` (R12). Прежний reference-adapter 1-08 (диапазон по timezone каждого проекта, «Для общего итога выберите даты») удалён. Состояния экранов этапа 4 — в [stage-4-screens.md](stage-4-screens.md).

**Консилиум.** В первом предварительном раунде дизайнер, доступность и рецензент в роли пользователя независимо дали совместимые рекомендации; формальное голосование R1 не заявляется. Во втором раунде направление явно согласовано единогласно, 3/3. После реализации и шести исправлений все три роли дали targeted PASS, 0 находок. Дизайнер просмотрел все 18 изображений, включая 11 обновлённых; проверены геометрия подписей 12 CSS px, длинные названия, темы и мобильные варианты. Независимые финальные QA/security-проверки выполняются отдельным этапом.

| Исправление | Реальный RED → GREEN |
| --- | --- |
| Разные периоды gap-блоков | Интеграционный тест реальных mock routes: 10 ноября против 1–7 ноября → одинаковые period/scope/gaps и 2303 текущих просмотра в KPI, ряду и breakdown |
| Comparison-only gap | Тест обнаружил предупреждение о неполных текущих значениях → отдельное «Данные прошлого периода недоступны»; текущий gap сохраняет предупреждение о доступной части |
| Мобильные оси | Browser RED: 4,8597 px → HTML-подписи, минимум 12 CSS px |
| Нулевая шкала | Unit RED: повторяющиеся целые отметки → уникальные отметки 0/1/2 |
| Неверный диапазон | Browser RED: молчаливый отказ → inline alert, `aria-invalid`/`describedby`, сохранение значений и фокуса; правильные даты применяются |
| Точность вывода | Unit RED: 2,05 % вместо 2,1 % → доли с одним знаком, относительное изменение целыми %, абсолютное с одним знаком п.п.; точное значение доступно с клавиатуры |

Независимый QA дерева `f19fd7fb8c37c71a91d474e76180ec213771912e` дал PASS, 0 находок; три подтверждённые находки ревью исправлены следующим ограниченным пакетом:

| Находка | Исправление и регрессия |
| --- | --- |
| Reference identity/catalog | Общий union-каталог задаёт ID/имя/timezone портфелю, ProjectList и membership. Browser RED для 052 и обеих zero-строк 055/056 → три успешных перехода с теми же ID/timezone/header. Альтернативные проекты имеют собственные typed envelopes/context: 052 сохраняет известные ненулевые метрики, отсутствующие series/breakdown явно unavailable; 055 сохраняет исходные 37 visitor-дней и 58 просмотров; отсутствующие блоки unavailable. Только 056 с never_received и нулевыми исходными счётчиками имеет empty series/breakdown. Rich/zero 051 сохранён. Ретайминга buckets и нового календарного алгоритма нет. |
| Лишний GET-параметр | Реальный `openapi-fetch` в памяти воспроизвёл `kind=custom` → query явно содержит только environment/from/to/compare. |
| Потерянный updating-state | Delayed-query RED сохранил старое 412 без пометки → Overview показывает «Обновляется» и `aria-busy=true` до ответа; затем новое 999, пометка снята и busy=false. |

Последующий focused-review выявил два дефекта копирования alternate DTO. Теперь `overview.metrics` всегда копирует `project.metrics`: имя сценария `zero` не обнуляет текущий трафик 055 (37 visitor-дней/58 просмотров). Нулевая база сравнения отличается от отсутствия текущего трафика; empty series/breakdown выбираются по исходному `never_received` и действительно нулевым значениям, без списка ID. Кроме того, envelope сохраняет `project.data_gaps`, включая известный текущий разрыв 054 за 3–4 ноября. Реальные mock-route тесты дали RED для 055, формы метрик 056 и разрыва 054, затем GREEN; HTML-проверка подтверждает предупреждение о доступной части периода. Общие JSON и 18 PNG не менялись.

Ранее интеграционный тест также воспроизвёл previous=1800 в ряду при KPI=0; согласованные standard/zero/partial DTO закрыли расхождение. Общий корпус golden-чисел не пересматривался.

**История эталонов 1-08 (до пересъёмки в 1-15).** Все 18 исходных macOS PNG были перенесены без изменения байтов из одобренного дерева `44ef4fd9eed387a0814b386b9cd40e00fb88a585`. SHA-256 манифеста (`имя:sha256`, строки отсортированы, разделитель LF): `88a8765f2c892c155bbba4e0879982843648eb1051c377eec88d6409a700dcfe`. Основные desktop — 1440×900, mobile — 390×844; дополнительные состояния — 1280×720. Также проверены 1280×800, 768×1024, 320 px и 200% текста.

| Экран | Desktop light | Desktop dark | Mobile light | Mobile dark |
| --- | --- | --- | --- | --- |
| Портфель | [PNG](../../frontend/e2e/reference-screens/linux/portfolio-light-desktop.png) | [PNG](../../frontend/e2e/reference-screens/linux/portfolio-dark-desktop.png) | [PNG](../../frontend/e2e/reference-screens/linux/portfolio-light-mobile.png) | [PNG](../../frontend/e2e/reference-screens/linux/portfolio-dark-mobile.png) |
| Обзор | [PNG](../../frontend/e2e/reference-screens/linux/overview-light-desktop.png) | [PNG](../../frontend/e2e/reference-screens/linux/overview-dark-desktop.png) | [PNG](../../frontend/e2e/reference-screens/linux/overview-light-mobile.png) | [PNG](../../frontend/e2e/reference-screens/linux/overview-dark-mobile.png) |
| Подключение | [PNG](../../frontend/e2e/reference-screens/linux/integration-light-desktop.png) | [PNG](../../frontend/e2e/reference-screens/linux/integration-dark-desktop.png) | [PNG](../../frontend/e2e/reference-screens/linux/integration-light-mobile.png) | [PNG](../../frontend/e2e/reference-screens/linux/integration-dark-mobile.png) |

Дополнительные состояния: [gap](../../frontend/e2e/reference-screens/linux/overview-gaps-light-desktop.png), [zero](../../frontend/e2e/reference-screens/linux/overview-zero-light-desktop.png), [partial](../../frontend/e2e/reference-screens/linux/overview-partial-light-desktop.png), [ошибка портфеля](../../frontend/e2e/reference-screens/linux/portfolio-error-light-desktop.png), [rejected](../../frontend/e2e/reference-screens/linux/integration-rejected-light-desktop.png), [check unavailable](../../frontend/e2e/reference-screens/linux/integration-unavailable-light-desktop.png).

**Исторический gate 1-08** выполнялся native Playwright на macOS. С 1-15 эталоны пересняты в закреплённом Linux amd64 образе; текущие ссылки выше ведут на Linux PNG. Порядок запуска и обновления приведён ниже. Допуск `maxDiffPixels: 100` и стандартный порог цвета Playwright сохранены.

**Проверки** (команды из `frontend/`). `pnpm gen:api` выполнен первым действием с tracked frontend-артефактом, diff пустой; `pnpm gen:api:check` — PASS. `pnpm typecheck` и `pnpm lint` — PASS. `pnpm test --maxWorkers=1` — 185/185, 14 файлов. `NEXT_TELEMETRY_DISABLED=1 pnpm build` — PASS, 2740 файлов без mock-маркеров; `NEXT_TELEMETRY_DISABLED=1 pnpm build:mock` — PASS. Последний запуск `METRILARK_E2E_EXISTING=1 pnpm e2e` — 33/33, 36,3 s: прежние 30 CSP/UI/comparison проверок и три новых перехода; все 18 native PNG-сравнений проходят без изменения эталонов. После пакета identity/query/placeholder normal/mock/Storybook пересобраны. Последний data-copy пакет прошёл normal/mock build (2740 файлов без mock-маркеров); CSP/aliases/production graph не изменены.

`STORYBOOK_DISABLE_TELEMETRY=1 NEXT_TELEMETRY_DISABLED=1 pnpm storybook:build` — PASS, 164 модуля; browser smoke — 9/9 stories, 0 page errors. Последний alternate-only data-copy fix не входит в module graph stories; этот build/smoke не повторялся. Preview запускается командой `STORYBOOK_DISABLE_TELEMETRY=1 pnpm storybook`. [Overview](http://127.0.0.1:6006/?path=/story/reference-reports--overview), [Data gaps](http://127.0.0.1:6006/?path=/story/reference-reports--data-gaps), [семь статусов](http://127.0.0.1:6006/?path=/story/reference-reports--seven-diagnostic-states). Бандлер предупреждает о размере Storybook-chunk и игнорировании директивы `use client` в клиентском preview; build/smoke проходят.

**CSP и зависимости.** Проба strict CSP прошла 30/30; после отдельного parent GO принят default staging/production из [ADR-0010](../adr/0010-http-headers-cors.md): `style-src self+nonce`, `style-src-attr unsafe-inline`. Production-fallback удалён, dev HMR сохранён, остальные директивы не ослаблены. Последний default gate проверяет этот вариант.

Storybook/react-vite 10.6.6, Vite 8.3.6 и Tailwind Vite 4.3.4 закреплены; релизы старше семи дней. Новый dev-only glob исправлен узким `@joshwooding/vite-plugin-react-docgen-typescript>glob:14.0.2` по [GHSA-3g3m-2fjr-6pw4](https://github.com/advisories/GHSA-3g3m-2fjr-6pw4). Граница совместимости major 13→14 проверена по используемому `globSync(absolute,cwd,ignore,nodir)`, Node 24 и реальной сборке/stories. Патч выпущен 2026-10-27. Frozen install — PASS; lifecycle esbuild явно запрещён (`false`). `pnpm audit --audit-level=high` — 0 high/critical, одна прежняя dev-only moderate [minimatch](https://github.com/advisories/GHSA-g3hv-75wg-m249), вне изменения зависимостей 1-08.

**Ограничения.** Физический notched device и реальный assistive technology не проверены. Accessibility-роль не подтверждала ручной error/retry-cycle; отдельный Playwright partial-error/retry-тест проходит и сохраняет успешные блоки. Реальные API/SDK и production-запуск не проверялись. Следующий тикет автоматически не запускался.

**Финальная независимая приёмка.** Свежий QA и свежий security-review подтвердили техническое дерево `650a19a0d821cd34c41c3787f37e6c6e2fe4c7cb`: оба PASS, 0 находок (QA дополнительно выполнил четыре независимые focused-проверки data-copy). Предыдущие полные независимые ревью и UI/UX-консилиум закрыты. Все подтверждённые находки исправлены, отклонённых или принятых с waiver находок нет. Перечисленные ограничения проверки устройств/реального AT и реальных API/SDK сохраняются.

## Приёмка 1-08 координатором

Принят source `85417904e28fd6b522a2e50e9fcc31c9ea4cff9d`, merge `43c6dbb` через `--no-ff`. Координатор проверил разрешённый scope всех 83 файлов, полный diff-check, обязательный trailer и чистое дерево. Между independently reviewed technical tree `650a19a0` и source commit изменён только factual report. Все 18 PNG побайтово совпадают с одобренным деревом `44ef4fd9`, SHA манифеста подтверждён независимо; 53 локальные ссылки в трёх изменённых документах целы. Выполнена собственная выборочная визуальная проверка итогового mobile/dark обзора, диагностики и нулевого состояния.

Приняты фактические результаты **185 unit / 33 E2E / 18 native image comparisons**, normal/mock builds, типы/lint/API generation и Storybook 9 stories; новый идентичный прогон не выполнялся. Собственные app/Storybook остановлены, порты 3107/6006 освобождены в 2026-11-13 00:43:19 UTC. Реальные API/SDK, физические устройства и AT не объявляются проверенными; отдельный контрактный seam portfolio presets/total остаётся передан 4-01. O-11 владельцем не закрывался.

Коммитов, push и внешних изменений не было.


## Перенос gate в образ, 1-15

Подготовлены все 18 Linux amd64 эталонов; обычный gate проходит 33/33. Папка `darwin/` удалена, ссылки на PNG ведут в [linux/](../../frontend/e2e/reference-screens/linux/). Допуск `maxDiffPixels: 100` и `updateSnapshots: "none"` не изменены. SHA-256 манифеста Linux (`имя:sha256`, сортировка имён, LF): `2d7b937f8d0fb1cdf169d610774c37c68ab8869c03b67f02c5cc8561489c1377`.

**Расширение поля «Пишет».** Координатор разрешил дополнительно менять [reference-screens.spec.ts](../../frontend/e2e/reference-screens.spec.ts) и [csp-gate.spec.ts](../../frontend/e2e/csp-gate.spec.ts). Причина — подтверждённая гонка гидратации под эмуляцией amd64: SSR-select уже доступен Playwright, но обработчик выбора темы ещё не подключён. Два исходных прогона дали 20 passed / 13 failed до PNG. В обоих spec-файлах выбор темы теперь повторяется через `expect(...).toPass` до фактического появления класса `light`/`dark`, максимум 5 секунд, интервалы 100/250/500 мс. Прежний лимит проверки темы не увеличен; фиксированной задержки нет. ThemeSwitcher и код приложения не менялись. Backlog в этом пакете не редактировался.

**Визуальная проверка разработчиком.** Просмотрены все 18 пар macOS/Linux: обе темы, desktop/mobile, gap, zero, partial, ошибка портфеля и два диагностических состояния. Данные, состояния, блоки и графики сохранены; есть различия растеризации текста и native-контролов. Например, в Linux мобильный портфель размещает среду рядом с checkbox сравнения, а macOS переносил её на следующую строку. Обрезаний и переполнения не обнаружено; проверки 320 px, tablet, 1280 px, 200% текста и axe проходят. Это самопроверка автора. Независимое ревью всех PNG и diff выполняет свежий ревьюер тикета, результат принимает координатор; его полный CI и независимая приёмка здесь не заявляются.

### Запуск

Из корня репозитория, с Docker и Python 3 на хосте:

```bash
# Только контейнерный e2e, без общей блокировки CI и без compose.
ROOT="$PWD" bash -c 'set -Eeuo pipefail; source scripts/ci/steps.sh; run_e2e_in_image'

# Намеренное обновление эталонов, затем обязательно обычный gate выше.
ROOT="$PWD" METRILARK_E2E_UPDATE=changed bash -c 'set -Eeuo pipefail; source scripts/ci/steps.sh; run_e2e_in_image'

# Проверки двух изменённых spec-файлов на хосте.
(cd frontend && pnpm run lint && pnpm run typecheck)
```

Только `METRILARK_E2E_UPDATE=changed` разрешает запись в linux/ и добавляет `--update-snapshots=changed`. Обычный запуск монтирует эталоны read-only; отсутствующий эталон и несовпадение проваливают gate. Результаты, expected/actual/diff и trace при падении остаются на хосте в игнорируемом `frontend/test-results/image-*/`. Прямой native-запуск `pnpm e2e` больше не является способом приёмки скриншотов.

**Общая блокировка CI.** В первом запуске разработчика `scripts/ci.sh --only frontend` ошибочно принял блокировку чужого живого прогона за stale: проверка `kill -0` из песочницы ненадёжна. После решения ведущего `scripts/ci.sh` не запускался вообще, ни с `--only`, ни полностью. Контейнерная функция вызывается напрямую; она не берёт и не удаляет блокировку. Compose `metrilark-ci` и чужие Docker-ресурсы не затрагивались. Коммиты продолжения делает ведущий: разработчику запрещены попытки записи в git в этой песочнице.

### Закрепление среды и решения консилиума

Единственная константа образа — `METRILARK_E2E_IMAGE` в [steps.sh](../../scripts/ci/steps.sh): `mcr.microsoft.com/playwright:v1.64.1-noble@sha256:2f05f8a734509a7b3f26a912639488ee08f58a7b292d14d62271bcff9038768f`. Обязательная платформа gate — `linux/amd64`, включая эмуляцию на Apple Silicon. Смена digest допускается только отдельным коммитом вместе с пересъёмкой всех эталонов и их ревью. Docker 24 с classic store не может привязать один index digest к двум локальным архитектурам: функция выбирает amd64-манифест из закреплённого индекса, а не из изменяемого тега.

| Решение | Основание и особые мнения |
| --- | --- |
| Один Linux gate и 18 эталонов; удалить darwin после замены | На macOS и в Linux CI запускается один образ. QA предлагал сохранить darwin до отдельного тикета; принято удаление, 2 против 1. Папка darwin удалена после съёмки и визуального сравнения 18 Linux PNG. |
| amd64 и закреплённый digest | Совпадает с архитектурой CI; arm64 проверяется отдельным экспериментом без изменения эталонов gate. |
| Полная установка и mock build внутри контейнера | Хостовые node_modules и .next не используются. Архитектор предлагал сборку на хосте; принято 2 против 1. |
| Node 24 из проверенного тарбола, pnpm через corepack | Node 26 образа не подходит engines проекта. Закреплён Node 24.22.2 от 2026-10-27 (старше двух недель на дату принятия); linux-x64.tar.gz SHA256: `361718c444e49af2ca5a110c83ba6a8901143f23ab285ebbef0341f391f482a9`. [Релизы](https://nodejs.org/dist/index.json), [SHA256](https://nodejs.org/dist/v24.22.2/SHASUMS256.txt). pnpm берётся из packageManager, install — frozen-lockfile. |
| Две сетевые фазы | Установка и build с сетью; новый контейнер с сервером и тестами — `--network none`. host.docker.internal не используется. |
| Контейнер от UID/GID пользователя | Временный HOME, cap-drop ALL, no-new-privileges, init, shm-size=1g. Нет privileged, ipc=host, docker.sock и host env. Дополнительные флаги отключения sandbox Chromium не добавлены. |
| Вся реализация в steps.sh | Security предлагал отдельный скрипт; принято 2 против 1. Хостовые install/lint/typecheck/test/gen:api:check/build/build:mock/audit сохранены. |

Исходники `frontend/`, `docs/contracts/` и `src/` обоих SDK (`sdk/browser`, `sdk/server-ts`; их импортируют контрактные тесты фронтенда, а `next build` проверяет их типы) сначала фильтруются во временный каталог: исключены `.git`, `.env*`, `node_modules`, `.next`, `target` и результаты предыдущих прогонов. Только эта очищенная копия монтируется read-only; внутри контейнера она копируется в рабочий каталог. Одноразовый именованный том `metrilark-e2e-*` передаёт установленный Node, зависимости и сборку между двумя фазами и удаляется при выходе. Он монтируется в `/tmp` с наследованием прав 1777: рабочий каталог создаёт текущий UID без root-контейнера. Долговременный кэш не вводился. bind mount рабочего каталога на этом Docker Desktop дал отказ при создании симлинков Node, поэтому рабочие файлы находятся на Linux filesystem тома.

### Повторная съёмка и amd64 против arm64

Повторная съёмка выполнена с полной установкой и сборкой в отдельной временной копии, в изначально пустую папку эталонов: 33/33, все 18 PNG также побайтово идентичны первым. Arm64 собран отдельно в arm64-варианте того же закреплённого индекса; только в экспериментальной копии использованы `--platform linux/arm64` и Node 24.22.2 linux-arm64.tar.gz с SHA256 `95c264150aceb7f3437a29fd6984924f5f8d1511ea3cbd6c508b83f6c555dae2`. Сначала выполнен обычный arm64 gate против копии amd64-эталонов — 33/33, без обновления. Затем все 18 arm64 PNG сняты в пустую временную папку для точного сравнения. Исходные amd64 эталоны в репозитории не изменились, SHA256 всех файлов проверены после экспериментов.

В таблице считается каждый пиксель, у которого отличается хотя бы один RGB-канал, без порога цвета и без исключения сглаживания. Размеры соответствующих PNG совпадают. Поэтому точная разница может превышать 100, хотя native-сравнение Playwright проходит: gate применяет свой стандартный порог цвета и обработку сглаживания. Gate и его допуск не ослаблялись.

| Экран | Повторная amd64, пиксели | arm64 против amd64, пиксели |
| --- | ---: | ---: |
| `integration-dark-desktop.png` | 0 | 184 |
| `integration-dark-mobile.png` | 0 | 0 |
| `integration-light-desktop.png` | 0 | 144 |
| `integration-light-mobile.png` | 0 | 0 |
| `integration-rejected-light-desktop.png` | 0 | 144 |
| `integration-unavailable-light-desktop.png` | 0 | 144 |
| `overview-dark-desktop.png` | 0 | 2526 |
| `overview-dark-mobile.png` | 0 | 0 |
| `overview-gaps-light-desktop.png` | 0 | 144 |
| `overview-light-desktop.png` | 0 | 144 |
| `overview-light-mobile.png` | 0 | 0 |
| `overview-partial-light-desktop.png` | 0 | 144 |
| `overview-zero-light-desktop.png` | 0 | 144 |
| `portfolio-dark-desktop.png` | 0 | 0 |
| `portfolio-dark-mobile.png` | 0 | 0 |
| `portfolio-error-light-desktop.png` | 0 | 0 |
| `portfolio-light-desktop.png` | 0 | 0 |
| `portfolio-light-mobile.png` | 0 | 0 |

### Проверки разработчика

| Проверка | Результат | Время |
| --- | --- | --- |
| Обновление Linux amd64 | 33/33, 18 PNG | 2,2 мин e2e; 171,898 с с установкой и сборкой |
| Обычный Linux amd64 gate, без обновления | 33/33 | 2,5 мин e2e; 211,927 с с установкой и сборкой |
| Повторная amd64 съёмка в пустую временную папку | 33/33, 0 пикселей по каждому экрану | 2,6 мин e2e; 217,064 с с установкой и сборкой |
| Arm64 gate против amd64 | 33/33 | 57,1 с e2e; 101,873 с с установкой и сборкой |
| Arm64 съёмка в пустую временную папку | exit 0, 18 PNG | 53,496 с |
| Мутация: удалён portfolio-light-desktop.png | ожидаемый exit 1, 32 passed / 1 failed | 137,178 с |
| Мутация: одна цифра 412 → 912 | ожидаемый exit 1, 28 passed / 5 failed | 141,020 с gate; 10,643 с повторной mock-сборки |
| Host lint и typecheck | PASS | отдельно не замерялось |
| bash -n, shellcheck, diff-check, локальные ссылки | PASS | отдельно не замерялось |

**Мутационные проверки.** Обе выполнены в отдельных временных копиях на amd64, без update-режима и с эталонами read-only. В одной удалён только `portfolio-light-desktop.png`: упал ровно его visual-тест с `A snapshot doesn't exist`. В другой изменена единственная цифра первого значения `412 → 912` в временной копии `docs/contracts/fixtures/dto/timeseries.json`; затем mock-вариант пересобран. Упали четыре основных PNG обзора и partial PNG. Native-сравнение показало соответственно 7169 / 362 / 7065 / 365 / 4970 отличающихся пикселей, все больше 100. Остальные 28 тестов прошли. Fixtures и PNG в репозитории после мутаций не изменились.

**Соблюдение инструкций.** Проверены `docs/process/workflow.md` и правила TypeScript. Текущие прямые указания координатора заменили прежнее требование запуска ci.sh и попыток коммита; никаких обходов песочницы, Git-записей, push, merge, rebase, deploy или перехода к следующему тикету не было.

Логи контейнерных прогонов и таблица точного сравнения сохранены вне репозитория; переносить сырьё в git не требуется. Полный CI и независимое ревью остаются ведущему. Следующий тикет не начинался.
