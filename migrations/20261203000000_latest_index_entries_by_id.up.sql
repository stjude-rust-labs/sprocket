-- Selects the latest entry for each link path by `id` instead of `created_at`.
-- `created_at` has a resolution of one second and comes from the clock of
-- whichever host wrote the entry, so it cannot order entries reliably. `id`
-- always increases with each insert.

drop index if exists idx_index_log_link_path_created_at;
create index idx_index_log_link_path_id on index_log(link_path, id desc);

drop view latest_index_entries;

create view latest_index_entries as
select id, run_id, link_path, target_path, created_at
from (
    select *,
           row_number() over (partition by link_path order by id desc) as rn
    from index_log
) ranked
where rn = 1
order by link_path;
