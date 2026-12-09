-- Removes the exit signal and termination reason columns from the `tasks`
-- table.
--
-- This is lossy: exit signals and termination reasons recorded by the forward
-- migration are discarded.

alter table tasks drop column termination_reason;
alter table tasks drop column exit_signal;
