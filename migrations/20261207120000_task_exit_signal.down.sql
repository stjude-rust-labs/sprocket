-- Removes the exit signal column from the `tasks` table.
--
-- This is lossy: exit signals recorded by the forward migration are discarded.

alter table tasks drop column exit_signal;
