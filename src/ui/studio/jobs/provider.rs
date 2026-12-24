use anyhow::{Context, Result, ensure};
use dbtools::{Source, charts::board::Board, library::Library};

use super::*;
use crate::{
    engine as engines,
    i18n::{tf, tr},
};

pub(super) struct Connections {
    pub all: Vec<ConnectionConfig>,
    pub state: AppState,
    pub session: Option<(String, Source)>,
}
fn temporary(c: &ConnectionConfig) -> bool {
    c.is_demo || c.prompt_password || c.is_in_memory()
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
            bindings.extend(step.action.target());
            for binding in bindings {
                let c = binding.resolve(&all)?;
                if temporary(c) {
                    ensure!(
                        c.id == self.active.config.id,
                        tf!(
                            "{} 需要在当前连接中运行",
                            "{} must run in the current connection",
                            c.name
                        )
                    );
                    ensure!(!armed || c.is_demo, tr("定时运行需要可独立重新打开的连接"));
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
            .context(tr("保存的连接已被移除"))?;
        let mut origin = original.clone();
        // Connection pickers can override a catalog on the live workspace.
        // For a job require the saved origin, including database and schema.
        let default = origin.kind.info().default_schema;
        if origin.schema.is_none() && default.is_some() && config.schema.as_deref() == default {
            origin.schema = default.map(Into::into);
        }
        binding.resolve(&[origin])?;
        ensure!(!config.lacks_file(), tr("SQLite 文件已移动或删除"));
        let logger = self.state.raw_query_logger(config.name.clone());
        let driver = engines::open(config, None, true, logger).await?;
        let namespace = dbtools::namespace(config, driver.as_ref()).await?;
        Ok(Source {
            driver,
            kind: config.kind.clone(),
            namespace,
        })
    }
}
