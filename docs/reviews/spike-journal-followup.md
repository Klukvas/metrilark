# 2-08 — отрицательный bounded design preflight

**ADR_REVIEW_REQUIRED; admitted candidates=0; 2-01 CLOSED.** STOP до SQL/source
freeze, диагностики и timing. Это результат ограниченного preflight, **не полный
PASS/завершение 2-08**, не runtime physical proof и не production acceptance.
Исходный commit: `a99a7387edd1acf1b1167660d29560e9ec382dd2`.

Источники: [полная карточка 2-08](../backlog/stage-2.md#2-08-модель-allocator-и-ограниченная-проверка-4h),
[ADR-0001 §5](../adr/0001-durable-ingestion-log.md#5-ключи-дедупликации),
[0-37 §C](journal-adr-revision.md#c-отрицательная-capacity-и-единственный-follow-up).
Исторические `spikes/journal/**` и 2-00 evidence не изменены и не импортируются
исполняемой моделью; новых PostgreSQL наблюдений нет.

## Консилиум 2-08

Два раунда, состав: architect, PostgreSQL, scientific QA. Позиции ниже переданы координатором; исполнитель не запускал новый консилиум.

| Раунд | Фактическая позиция |
| --- | --- |
| R1 architect | BOTH-4h и event-4h/business-1h нарушают physical cap 90min. Hourly/hourly+UNNEST можно рассматривать только при отдельном разрешении и доказанном maintenance; иначе STOP. |
| R1 PostgreSQL | 4h любой keytable невозможно; hourly schedule 97h24m+9m=97h33m превышает 97h30m, FINALIZE/retry/skips не дают требуемой верхней границы. Final: ADR_REVIEW_REQUIRED. |
| R1 QA | Независимый event-4h counterexample; hourly/hourly возможно обсуждать лишь при принятом scope/council разрешении, иначе STOP. |
| R2 | Architect и QA после обмена позициями явно подтвердили отсутствие автоматического fallback, zero candidates и STOP. PostgreSQL final R1 оставлен без изменения; отдельный второй письменный голос не заявляется. Координатор зафиксировал итоговое единогласие трёх ролей. |

Финальных особых мнений нет. Консилиум не выбрал новую topology, TTL или SQL.
Замена `ANY` на deduplicated `unnest JOIN` не исправляет physical retention.
Условная SQL-гипотеза 0-37 не стала допущенным SQL candidate.

## Точная необходимая проверка

[Модель](../../spikes/journal-followup/retention.py) использует integer µs
(PostgreSQL timestamp precision 6), inclusive lower lookup `accepted_at >= received_at−W`,
целую физически удаляемую leaf и физический cap W+90min. Момент DROP трактуется
как атомарное исчезновение строк; для отрицательного вывода задержки равны нулю.
Для первой строки `a`, последней `b` допустим только интервал
`[b+W+1µs, a+W+90min]`: в точный `b+W` поздняя строка ещё нужна.

Две строки `t` и `t+4h−1µs` дают earliest DROP `t+W+4h`, deadline
`t+W+1.5h`: пустой интервал с разрывом 2.5h для обеих keytables, W=96h/168h.
BOTH-4h отвергнут по обеим таблицам; event-4h/business-1h также отвергнут
по event. Hourly business проходит лишь идеальную необходимую арифметику;
это не admission hybrid topology и не maintenance/HMAC/locks proof.
Положительная граница width=90min допустима в идеальной модели ровно в один
момент; width=90min+1µs недопустима. Общая модель требует width≤90min,
но этого недостаточно для runtime lifecycle.

Отдельный hourly witness по исходному ADR: leaf `[t,t+1h)`, event threshold
`t+97h15m`; 10min grid `:04/:14/:24` даёт предыдущий запуск `t+97h14m`
и первый после threshold `t+97h24m`. Остаток старого snapshot 9min допустим
при описанном 10min sampler/11min DETACH timeout. Даже нулевая остальная
задержка даёт физический DROP `t+97h33m > t+97h30m`.
Это **один разрешённый schedule counterexample**, не утверждение невозможности
всех альтернативных maintenance contracts. Прерывание/FINALIZE/retry/skipped
runs сами по себе также не задают physical deadline. Hourly fallback не принят.

## Выполненные проверки и границы

Ресурсный профиль **MODEL_LIGHT**: stdlib, маленькие frozen value objects,
без seed/fixture массивов, внешних зависимостей и импорта исторического spike.
[Независимые тесты](../../spikes/journal-followup/test_retention.py): 756 малых
исчерпывающих случаев (4 начала ×7 spans ×3 окна ×9 overhangs) по исходному
inclusive lookup predicate, 6 width-boundary случаев и 10 epsilon случаев для
двух W, BOTH/hybrid, hourly witness, immutability/input validation, negative status.

Из корня worktree фактически выполнены:

| Команда | Наблюдаемый результат |
| --- | --- |
| `PYTHONDONTWRITEBYTECODE=1 python3 -B -m unittest discover -s spikes/journal-followup -p 'test_*.py' -v` | exit 0; 7 tests, OK; 0 failures/skips |
| `PYTHONDONTWRITEBYTECODE=1 python3 -B spikes/journal-followup/run_preflight.py` | exit 0; JSON: ADR_REVIEW_REQUIRED, admitted_candidates=0, четыре retention cases, один hourly witness |
| `git diff --check` | exit 0; no output |
| `git diff --cached --check` | exit 0; no output; actual staged diff reviewed, 5 owned files |
| `PYTHONDONTWRITEBYTECODE=1 python3 -B -` (inline pathlib/re local-link checker) | exit 0; 9 local links, 3 anchors: PASS |

[Runner](../../spikes/journal-followup/run_preflight.py) публикует JSON в stdout;
exit 0 не является acceptance. Full allocator/eligibility/restore MODEL **NOT_RUN**;
R2–R7 required vectors **NOT_COMPLETED**; freeze, SQL diagnostics и performance
**NOT_RUN**. HMAC destruction, actual SQL locks/two-kid equivalence, allocator
phases/restore, physical lifecycle и полная B1/10/100 capacity не проверены.
Не запускались Docker/PostgreSQL/app, install, load, full CI, линтер или typechecker.
Полная allocator MODEL остаётся обязательной будущей работой после отдельно
разрешённого contract fix и нового dispatch; данный STOP её не заменяет.

## Область и инструкции

Запись только `spikes/journal-followup/**` и этот report. Backlog, ADR, handoff,
продукт/CI и historical spike не менялись.
Коммитов, push и внешних изменений не было.

Других waivers нет.

## Финальная приёмка отрицательного эксперимента

Родитель сообщил о завершённых свежих независимых review: **QA PASS, 0 findings** и **ревью PASS, 0 findings**. Его проверка фактического diff, scope и неизменности historical evidence — PASS; собственный прогон координатора — **7 tests PASS**. Отрицательный bounded preflight завершён и reviewed; приёмка ограничена этим экспериментом. **Полный 2-08 по-прежнему NOT PASS**, allocator/eligibility/restore MODEL **NOT_RUN**, R2–R7 **NOT_COMPLETED**, **2-01 CLOSED**. Этот фактический footer проверен исполнителем по diff; код не менялся и повторно не тестировался.
