use anyhow::{Context, Result, ensure};
use dbtools::{Source, charts::board::Board, library::Library};

use super::*;

pub(super) struct Connections {
    pub all: Vec<ConnectionConfig>,
    pub state: AppState,
    pub session: Option<(String, Source)>,
}
fn temporary(c: &ConnectionConfig) -> bool {
    c.is_demo
        || c.prompt_password
        || (c.kind == DatabaseKind::Sqlite && c.sqlite_path.as_deref() == Some(":memory:"))
}

impl Studio {
    pub(super) fn job_sources(&self) -> Vec<ConnectionConfig> {
        let mut all = vec![self.active.config.clone()];
        all.extend(
            self.configs
                .iter()
                .filter(|c| c.id != self.active.config.id && !c.is_demo)
                .cloned(),
        );
        all
    }
    pub(super) fn provider(&self, job: &Job, armed: bool) -> Result<Arc<Connections>> {
        let all = self.job_sources();
        job.review(&all)?;
        let mut session = None;
        for step in &job.steps {
            let mut bindings = vec![&step.source];
            if let Action::Transfer { target, .. } = &step.action {
                bindings.push(target)
            }
            for binding in bindings {
                let c = binding.resolve(&all)?;
                if temporary(c) {
                    ensure!(
                        c.id == self.active.config.id,
                        "{} 需要在当前连接中运行",
                        c.name
                    );
                    ensure!(!armed || c.is_demo, "定时运行需要可独立重新打开的连接");
                    self.active.driver.ensure_can_reopen()?;
                    session = Some((c.id.clone(), self.source()));
                }
            }
        }
        Ok(Arc::new(Connections {
            all,
            state: self.state.clone(),
            session,
        }))
    }
}

#[async_trait::async_trait]
impl engine::Connector for Connections {
    fn readonly(&self, binding: &Binding) -> Result<bool> {
        Ok(binding.resolve(&self.all)?.read_only)
    }
    fn board(&self, binding: &Binding) -> Result<Board> {
        let cfg = binding.resolve(&self.all)?;
        Ok(Library::scoped("dashboards.json", cfg)?
            .load::<Board>()?
            .data)
    }
    async fn open(&self, binding: &Binding) -> Result<Source> {
        let config = binding.resolve(&self.all)?;
        if let Some((id, source)) = &self.session
            && id == &binding.id
        {
            return Ok(source.clone());
        }
        // Never let a moved SQLite path create an empty replacement, or
        // silently reuse a connection edited since the timer was armed.
        let saved = crate::config::connection::load_connections()?;
        let original = saved
            .iter()
            .find(|c| c.id == binding.id)
            .context("保存的连接已被移除")?;
        let mut origin = original.clone();
        // Connection pickers can override a catalog on the live workspace.
        // For a job require the saved origin, including database and schema.
        if origin.kind == DatabaseKind::Postgres
            && origin.schema.is_none()
            && config.schema.as_deref() == Some("public")
        {
            origin.schema = Some("public".into());
        }
        binding.resolve(&[origin])?;
        if config.kind == DatabaseKind::Sqlite {
            let path = config
                .sqlite_path
                .as_deref()
                .context("SQLite 文件路径缺失")?;
            ensure!(
                std::path::Path::new(path).is_file(),
                "SQLite 文件已移动或删除"
            );
        }
        let logger = self.state.raw_query_logger(config.name.clone());
        let driver = crate::ui::connections::open_driver(config, None, true, logger).await?;
        let namespace =
            if config.kind == DatabaseKind::Postgres && config.catalog_namespace().is_empty() {
                driver
                    .current_schema()
                    .await?
                    .context("PostgreSQL 没有可用架构")?
            } else {
                config.catalog_namespace().into()
            };
        Ok(Source {
            driver,
            kind: config.kind.clone(),
            namespace,
        })
    }
}
