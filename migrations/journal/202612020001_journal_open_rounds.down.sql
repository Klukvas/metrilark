-- Removes the 2-33 listing of open readback rounds and its index.
DROP FUNCTION journal.readback_open_operations();
DROP INDEX journal.readback_phase_operation;
