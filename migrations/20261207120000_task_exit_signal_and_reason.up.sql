-- Adds exit signal and termination reason columns to the `tasks` table.
--
-- `exit_signal` is the number of the signal that terminated an execution
-- attempt (for example, `9` for `SIGKILL`). It is `null` when the attempt
-- exited normally, did not complete, or was recorded before this column
-- existed.
--
-- `termination_reason` is the reason the scheduler gave for ending an
-- execution attempt, such as LSF's `TERM_MEMLIMIT` or Slurm's
-- `OUT_OF_MEMORY`. It is `null` when the attempt completed normally, the
-- backend gives no reason, or the attempt was recorded before this column
-- existed.

alter table tasks add column exit_signal integer;
alter table tasks add column termination_reason text;
