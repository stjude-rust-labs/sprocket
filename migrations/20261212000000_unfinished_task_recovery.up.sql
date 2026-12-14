-- Earlier versions could publish a terminal run before the task monitor
-- flushed, or miss initializing and localizing attempts during recovery.
-- The missing outcomes cannot be inferred from the run's outcome.
update tasks
set status = 'orphaned',
    error = 'the run finished without a recorded outcome for this task',
    completed_at = current_timestamp
where status in ('initializing', 'localizing', 'pending', 'running')
  and exists (
      select 1 from runs
      where runs.id = tasks.run_id
        and runs.status in ('completed', 'failed', 'canceled', 'orphaned')
  );
