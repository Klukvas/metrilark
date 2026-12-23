-- Drops only the column; its column grants go with it. The runner of the same
-- release reads and writes the column, so roll the worker back first.
ALTER TABLE public.deletion_job DROP COLUMN last_failed_at;
