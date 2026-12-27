//! What the server monitor of SQLite shows.
use crate::{engine::Monitor, studio::monitor::Topic};

pub(super) struct Server;

#[async_trait::async_trait]
impl Monitor for Server {
    fn topics(&self) -> &'static [(Topic, &'static str)] {
        &[
            (
                Topic::Summary,
                "SELECT 'SQLite' AS metric, sqlite_version() AS value
UNION ALL SELECT '数据库大小 / B', CAST(page_count*page_size AS TEXT) FROM pragma_page_count, \
                 pragma_page_size
UNION ALL SELECT '空闲页 / B', CAST(freelist_count*page_size AS TEXT) FROM pragma_freelist_count, \
                 pragma_page_size
UNION ALL SELECT '日志模式', journal_mode FROM pragma_journal_mode
UNION ALL SELECT '外键约束', CASE foreign_keys WHEN 0 THEN 'OFF' ELSE 'ON' END FROM \
                 pragma_foreign_keys
UNION ALL SELECT '表数量', CAST(count(*) AS TEXT) FROM main.sqlite_master WHERE type='table' AND \
                 name NOT LIKE 'sqlite_%'
UNION ALL SELECT '视图数量', CAST(count(*) AS TEXT) FROM main.sqlite_master WHERE type='view'
UNION ALL SELECT '索引数量', CAST(count(*) AS TEXT) FROM main.sqlite_master WHERE type='index'
UNION ALL SELECT '触发器数量', CAST(count(*) AS TEXT) FROM main.sqlite_master WHERE type='trigger'",
            ),
            (
                Topic::Tables,
                "SELECT name, type, tbl_name, rootpage, sql FROM main.sqlite_master WHERE name \
                 NOT LIKE 'sqlite_%' ORDER BY type,name LIMIT 2000",
            ),
            (
                Topic::Indexes,
                "SELECT m.name AS table_name,i.name AS index_name,i.[unique] AS \
                 unique_index,i.origin,i.partial FROM main.sqlite_master m JOIN \
                 pragma_index_list(m.name,'main') i WHERE m.type='table' ORDER BY 1,2 LIMIT 2000",
            ),
            (
                Topic::Settings,
                "SELECT 'journal_mode' AS option, journal_mode AS value FROM pragma_journal_mode
UNION ALL SELECT 'user_version',user_version FROM pragma_user_version
UNION ALL SELECT 'page_size',page_size FROM pragma_page_size
UNION ALL SELECT 'cache_size',cache_size FROM pragma_cache_size
UNION ALL SELECT 'synchronous',synchronous FROM pragma_synchronous
UNION ALL SELECT 'auto_vacuum',auto_vacuum FROM pragma_auto_vacuum
UNION ALL SELECT 'compile',compile_options FROM pragma_compile_options",
            ),
        ]
    }
}
