-- Takes back only the 4-07 S23b column; the step-7 set of 202612160002 stays.
REVOKE UPDATE (closed_h) ON journal.journal_cursor FROM failover;
