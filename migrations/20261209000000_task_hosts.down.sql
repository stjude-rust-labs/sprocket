-- Removes the execution hosts column from the `tasks` table.
--
-- This is lossy: hosts recorded by the forward migration are discarded.

alter table tasks drop column hosts;
