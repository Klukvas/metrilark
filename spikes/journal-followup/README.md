# 2-08: negative bounded design preflight

Результат: **ADR_REVIEW_REQUIRED**, допущенных кандидатов **0**, 2-01 **CLOSED**.
Это только необходимая retention-проверка и один допустимый maintenance witness;
полная allocator/eligibility/restore MODEL и приёмка 2-08 не выполнены.

Из корня worktree, без зависимостей и записи bytecode:

```sh
PYTHONDONTWRITEBYTECODE=1 python3 -B -m unittest discover -s spikes/journal-followup -p 'test_*.py' -v
PYTHONDONTWRITEBYTECODE=1 python3 -B spikes/journal-followup/run_preflight.py
```

Runner выводит JSON в stdout. Exit 0 означает успешное выполнение negative
preflight, **не PASS 2-08**. Времена — целые микросекунды относительно начала leaf.
`retention.py` использует frozen value objects; тесты независимо перебирают
inclusive lookup predicate в малом пространстве и проверяют точные границы.

Для строк в `t` и `t+width−1µs` inclusive lookup в точный W требует
`DROP >= t+W+width`; physical deadline первой строки — `t+W+90min`.
При width=4h интервал пуст для W=96h и W=168h. При width=90min он содержит
один идеальный момент; width=90min+1µs уже невозможна. Это арифметика мгновенного
DROP без задержек, не доказательство физического PostgreSQL lifecycle.

Исходные требования, консилиум, ограничения и фактические проверки:
[отчёт](../../docs/reviews/spike-journal-followup.md).
