-- 4-07 S23b (decision R-18): rolling the processing cursor back after a
-- restore sets its certificate together with the position, and a processed
-- certificate carries closed_h (journal_cursor_certificate_check). Without
-- the column the rollback could not write a valid cursor at all. Only this
-- column joins the step-7 set; last_cycle_id and the rest stay the worker's.
GRANT UPDATE (closed_h) ON journal.journal_cursor TO failover;
