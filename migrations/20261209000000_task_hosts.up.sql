-- Adds an execution hosts column to the `tasks` table.
--
-- `hosts` is a JSON array of the hostnames the LSF or Slurm scheduler ran an
-- execution attempt on. It lets slow or failing attempts be traced to the
-- nodes they ran on. It is `null` for other backends, for attempts that never
-- started, and for attempts recorded before hosts were tracked.

alter table tasks add column hosts text;
