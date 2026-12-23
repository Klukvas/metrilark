-- Removes only the S2 bootstrap routine and its receipt table.
DROP FUNCTION journal.bootstrap_dataset();
DROP TABLE journal.dataset_bootstrap_receipt;
