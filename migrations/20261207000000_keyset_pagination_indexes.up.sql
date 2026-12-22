-- Indexes for keyset (cursor) pagination of list queries.
--
-- List queries sort by `created_at`, then by row ID, and start each page after
-- the last row of the previous page. Each index below matches the filter and
-- sort columns of one list query, so a page is read by seeking into the index
-- instead of scanning past earlier rows. SQLite appends the row ID to every
-- index, so it is not listed explicitly.

create index idx_sessions_created_at on "sessions"(created_at);
create index idx_runs_status_created_at on runs("status", created_at);
create index idx_tasks_run_id_created_at on tasks(run_id, created_at);
create index idx_tasks_status_created_at on tasks("status", created_at);
create index idx_task_logs_task_created_at on task_logs(task_name, created_at);
create index idx_task_logs_task_source_created_at on task_logs(task_name, "source", created_at);
