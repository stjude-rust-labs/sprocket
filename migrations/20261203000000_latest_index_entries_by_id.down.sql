drop index if exists idx_index_log_link_path_id;
create index idx_index_log_link_path_created_at on index_log(link_path, created_at desc);

drop view latest_index_entries;

create view latest_index_entries as
select id, run_id, link_path, target_path, created_at
from (
    select *,
           row_number() over (partition by link_path order by created_at desc) as rn
    from index_log
) ranked
where rn = 1
order by link_path;
