-- `created_at` has a resolution of one second, so entries for the same link
-- path that are created within the same second tie. Break ties by `id` so that
-- the most recently inserted entry is the latest.

drop view latest_index_entries;

create view latest_index_entries as
select id, run_id, link_path, target_path, created_at
from (
    select *,
           row_number() over (partition by link_path order by created_at desc, id desc) as rn
    from index_log
) ranked
where rn = 1
order by link_path;
