-- Adds an exit signal column to the `tasks` table.
--
-- `exit_signal` is the number of the signal that terminated an execution
-- attempt (for example, `9` for `SIGKILL`). It is `null` when the attempt
-- exited normally, did not complete, or was recorded before this column
-- existed.

alter table tasks add column exit_signal integer;
