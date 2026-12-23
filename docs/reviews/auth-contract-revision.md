# 0-39: auth wire-контракт и нормализация

Статус: принят, source `9fab556`, merge `373935b6`; runtime 1-04 NOT_TESTED. База `59a8f70`, ветка `t/0-39-auth-contract`. Получатель runtime — **1-04**. Это ограниченная поправка трёх пробелов, обнаруженных при подготовке auth, без повторного аудита API, реализации auth или запуска следующего тикета.

## Решение консилиума

Координатор передал результат двух раундов трёх независимых ролей: architect, security и scientific QA. Дорогие для отката auth-решения подтверждены вторым раундом: **FINAL YES 3/3, без dissent**. Ниже зафиксирован точный итог, а не новый раунд или новые решения. ADR-0003 §§2/7/17 не меняется: поправка согласует с ним OpenAPI и fixtures.

| Пробел | Принято всеми тремя ролями во втором раунде | Граница |
| --- | --- | --- |
| Content-Type | Shared `AuthUnsupportedMediaType`: JSON `Error` с `code` const `unsupported_media_type` на ровно 14 unsafe операциях 1-04; existing 400 refs используют `AuthBadRequest` без обещания wrong-CT 400 | Origin/Fetch 403 → conditional media 415 → session CSRF 403 неизменно. Любой CT header или непустое тело требует JSON; пустая HTML-форма тоже 415; no-body/absent-CT проходит media boundary |
| Пароль | Existing `Password`: raw string/writeOnly без raw 15/128; NFKC → 15…128 → context/offline filter. Login/PasswordRequest сохраняют minLength1, убирают raw max128, сравнивают после NFKC без повторной политики нового пароля | Raw130 decomposed → normalized65 должен создаваться и проходить login/reauth; нового raw cap сверх общего body limit нет. Shared invitation Password меняется только механически |
| Email | Новый `AuthEmailInput` raw string без format/email и raw max254; только LoginRequest.email и EmailRequest.email | Exact Unicode White_Space trim → ASCII dot-atom local≤64 → UTS-46 IDNA2008 non-transitional lower A-label domain → normalized total≤254. `email_invalid`/`email_unsupported` сохраняются; existing output Email и остальные refs не меняются |

14 операций: `login`, `logout`, `register`, `confirmRegistration`,
`requestRecovery`, `confirmRecovery`, `reauthenticate`, `confirmEmailChange`,
`updateMe`, `changePassword`, `requestEmailChange`, `cancelEmailChange`,
`revokeMySession`, `revokeOtherSessions`.

Четыре GET `getSession/getMe/listMySessions/listMySecurityEvents` и маршруты
`lookupInvitation/acceptInvitation/deleteMe` (1-05) не менялись. Shared `Error`
enum и прежний `BadRequest` для будущих операций сохранены.

## Изменения и проверяемые границы

- [OpenAPI](../contracts/api.openapi.yaml): точные response refs, raw input и
  описание момента применения нормализации; top-level CSRF уточняет, что anonymous
  auth POST также проверяет Content-Type, без session CSRF-токена.
- [Auth fixtures](../contracts/fixtures/vectors/auth.json) и
  [checker](../contracts/fixtures/checks/auth.py): фактические operation requestBody,
  36 векторов, пять mutation NegativeCase в существующем verifier; shared
  `checks/schemas.py` не менялся. 415 проверяется также валидатором Error shape и
  отвергает wrong code/отсутствующее message.
- [Generated TS](../../frontend/src/lib/api/schema.gen.ts) получен существующим
  `pnpm gen:api`; helpers, UI и mocks не потребовали правок.
- [Карточка](../backlog/stage-0.md#0-39-согласование-auth-wire-контракта-с-нормализацией),
  её строка backlog и append-only [receiving](stage-0-fix-handoff.md#после-0-39--auth-wire-контракт-для-1-04).

Wire acceptance не является semantic-policy acceptance. ASCII14/15/128/129 и
`ﬃ` ×4/5/43 проходят raw schema; NFKC длины 12 и129 отвергаются политикой сервера.
`e` + combining acute ×65 даёт raw130 → NFKC65 и проходит те же request refs
создания, login и reauth. Fullwidth `metrilark` + padding сверяет точную NFKC
строку; context/offline filter выполняет 1-04 после NFKC, здесь он не реализован.

Email expected forms содержат exact White_Space по краям, дополнительные control
U+001C (не обрезать), local64/65, normalized254/255, case-preserving local/canonical,
U-label `BÜCHER`, non-transitional `faß.de`, raw padding больше254 и IDNA expansion
raw232 → normalized256 (email_invalid). Это ожидаемые boundary oracles для 1-04;
checker проверяет raw schema acceptance и согласованность положительных форм,
но **не вычисляет полный UTS-46 и не доказывает runtime email classification**.
Подробности — [fixture README](../contracts/fixtures/README.md#auth-граница-wire-input-и-нормализации-0-39).

## Проверки и исходный RED

Все fixture-команды ниже используют существующее pinned CI-окружение:
`target/ci/venv/bin/python3.14`.
Новые зависимости не добавлялись. Никакого PASS без schema checks нет.

1. **Исходный baseline**, до правки: `python3.14 -I docs/contracts/fixtures/verify.py --require-schema`
   → `OK: 25 vectors, 37 ids, 23 golden, 435 privacy, 44 dto, 22 csv, with schema checks; self-test: 97 broken fixtures rejected`.
2. **RED**, новый auth checker против исходного OpenAPI через `auth.check(load_schemas())`:
   `auth:415: expected exactly 14 auth operations, got []`; existing malformed-JSON
   400 refs ещё обещали wrong-CT 400; `auth:password: new password must have no raw
   length bounds`; raw130 decomposed отвергался в confirmRegistration,
   confirmRecovery, changePassword, login и reauthenticate; `auth:email-wire`
   отвергал trim-before-length во всех четырёх email-input операциях. Это реальные
   operation refs, а не только наличие компонентов.
3. **GREEN**, тот же full `--require-schema` verifier после изменения:
   `OK: 25 vectors, 37 ids, 23 golden, 435 privacy, 44 dto, 22 csv, 36 auth, with schema checks; self-test: 102 broken fixtures rejected`.
   Дополнительные пять мутаций: drop logout415, вернуть raw new-password bounds,
   вернуть credential max128, вернуть raw email format/max254, ослабить output Email.
4. `npx --yes @redocly/cli@2.77.0 lint --format=stylish docs/contracts/api.openapi.yaml`
   → valid, exit0; **30 warnings** в прежних untouched preflight/required-property
   участках. Это не zero-warning lint. После wrap-only правки описания смысл YAML
   и warning areas не менялись.
5. `pnpm gen:api` → openapi-typescript7.13.0 generated; `pnpm gen:api:check`
   → `OK: API types match the contract.`
6. В `frontend/`: `pnpm typecheck` → exit0; `pnpm lint` → exit0;
   `pnpm test` → **14 files /185 tests passed**. Повтор после изменений только
   fixture/docs не требовался.
7. **Первый build FAIL** с symlink на существующий root `frontend/node_modules`:
   `Could not find the Next.js package (next/package.json)`; Turbopack ограничивает
   resolution корнем worktree. Удалён только созданный этим тикетом symlink,
   `pnpm --dir frontend install --offline --frozen-lockfile` →521 reused,
   0 downloaded; manifest/lockfile без изменений. Перед тяжёлыми командами
   `df -h /` →656Gi available. **Повтор `pnpm --dir frontend build` PASS**:
   compiled1451ms, TS1601ms, `OK: 2740 build files, no mock markers.`
8. `black --check docs/contracts/fixtures/checks/auth.py` → unchanged;
   `mypy --follow-imports=skip docs/contracts/fixtures/checks/auth.py` → success.
   Первый style/type проход обнаружил форматирование и два payload no-redef;
   исправлены, финальные команды выше зелёные. Ruff локально отсутствует, его
   результат не заявлен; новые packages ради проверки не устанавливались.
9. Mechanical baseline/current YAML comparison: ровно14 response-only operation
   changes; все остальные 81 операции неизменны; `Email`, `Error`, shared `BadRequest`
   полностью равны базе. `git diff --check` → exit0; локальная проверка ссылок/якорей
   →102 local links в пяти изменённых Markdown-файлах, 0 problems.

Сообщённый координатором отдельный diagnostic baseline на Python3.11 падал в
существующем golden hour24 self-test (`ValueError`, hour0…23). Этот тикет не
переписывает golden/selftest и не скрывает тот diagnostic результат. Проверенный
здесь **pinned CI Python3.14 baseline и финальный full verifier прошли**.

Runtime auth/Argon2/offline filter/UTS-46 parser/SMTP/DB и полный shared CI не
запускались и не объявлены PASS. Docker, PG/CH, browser и heavy-load вне scope.

## Независимое review и factual correction

Свежий QA проверил весь diff: PASS, 0 findings. Свежий ревьюер подтвердил technical/security PASS, 0 technical findings; единственный minor — неверное название третьей роли консилиума в этом отчёте. Атрибуция исправлена на фактический состав architect + security + scientific QA. Эта правка касается только отчёта. Свежий focused QA factual/integrity review — FINAL PASS, 0 findings: фактический minor закрыт, пять технических hashes неизменны. Это целевое factual closure после ревьюер technical/security PASS, а не новый полный аудит.

## Инструкции и границы

Developer — единственный repository writer; independent reviewers read-only. Current dispatch запрещает stage/commit до review GO; merge/push/deploy/external writes не делались. Новый report фиксирует уже принятое решение; policy/ADR не правились. Формат commit trailer из project handoff имеет приоритет над общим no-attribution правилом при последующем разрешённом коммите. Следующая задача автоматически не начата.

## Приёмка 0-39 координатором

Принят source `9fab556100411f7604ad23645e675acb3d23bbcc`, reviewed tree `725bd10744f1895aab1a1c7ff5fa3794d80045cd`, merge `373935b6`. Root прочитал actual OpenAPI/fixture/receiving delta, проверил exact scope10files, clean head, trailer и diff check; новых findings нет. Whole QA PASS0 и ревьюер technical/security PASS0 приняты; единственный factual minor исправлен и закрыт свежим focused QA PASS0 с пятью неизменёнными technical hashes, без заявления о повторном whole review.

Evidence: 36 auth-векторов, 102 negative fixture checks, gen/check/typecheck/lint/185 frontend unit/build2740files no-mocks PASS. Исходный symlink build FAIL и успешный retry после local offline install сохранены; lockfile не менялся. Root тождественные проверки не повторял. Merge сохранил оба append handoff дословно, остальные восемь reviewed files побайтово совпали с source; принятые статусы 3-00 и 2-09 сохранены, staged diff check PASS. Runtime auth/Argon2/UTS46/SMTP/PG остаются за 1-04, не объявлены выполненными. Источники инструкций и конфликты перечислены выше; новых waiver нет.
