//! Settings of the opt-in SQL assistance.
use super::*;
use crate::i18n::{tf, tr};

impl Workspace {
    pub(super) fn save_ai_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let endpoint = self
            .fields
            .ai_endpoint
            .read(cx)
            .value()
            .to_string()
            .trim()
            .to_owned();
        let model = self
            .fields
            .ai_model
            .read(cx)
            .value()
            .to_string()
            .trim()
            .to_owned();
        let api_key = zeroize::Zeroizing::new(self.fields.ai_api_key.read(cx).value().to_string());
        if let Err(error) = crate::ai::validate_endpoint(&endpoint) {
            *self.notice.lock() = tf!(
                "AI 服务地址无效 · {error}",
                "Invalid AI service address · {error}"
            );
            cx.notify();
            return;
        }
        if model.is_empty() {
            *self.notice.lock() = tr("请填写服务商支持的模型名称").into();
            cx.notify();
            return;
        }
        {
            let input = &self.fields.ai_api_key;
            input.update(cx, |input, cx| input.set_value(String::new(), window, cx));
        }
        let runtime = self.runtime.clone();
        let notice = self.notice.clone();
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run_blocking(move || {
                    let _credential_guard = crate::config::keyring::credential_write_lock();
                    let account = crate::ai::account_for(&endpoint)?;
                    let change = !api_key.trim().is_empty();
                    let keyless = !change && crate::ai::is_local(&endpoint);
                    if !change
                        && !keyless
                        && crate::config::keyring::get_ai_api_key(&account)?.is_none()
                    {
                        anyhow::bail!(tr("此地址没有单独保存的密钥，请填写 API 密钥"));
                    }
                    let previous_key = if change {
                        crate::config::keyring::get_ai_api_key(&account)?
                    } else {
                        None
                    };
                    if change {
                        crate::config::keyring::set_ai_api_key(&account, &api_key)?;
                    }
                    if let Err(error) = crate::config::settings::set_ai_config(
                        endpoint,
                        model,
                        account.clone(),
                        keyless,
                    ) {
                        if change {
                            if let Some(previous) = previous_key {
                                crate::config::keyring::set_ai_api_key(&account, &previous)?;
                            } else {
                                crate::config::keyring::delete_ai_api_key(&account)?;
                            }
                        }
                        return Err(error);
                    }
                    Ok(crate::config::settings::load())
                })
                .await;
            let message = match &result {
                Ok(saved) if saved.ai_keyless => tr("已保存本机服务设置，不发送密钥").to_owned(),
                Ok(_) => tr("已保存 AI 设置，密钥按服务地址分别管理").to_owned(),
                Err(e) => tf!(
                    "保存 AI 设置失败 · {e}",
                    "Could not save the AI settings · {e}",
                    e = error_text(e)
                ),
            };
            *notice.lock() = message.clone();
            let _ = this.update(cx, |s, cx| {
                if let Ok(saved) = result {
                    s.settings_snapshot.ai_model = saved.ai_model;
                    s.settings_snapshot.ai_endpoint = saved.ai_endpoint;
                    s.settings_snapshot.ai_keyless = saved.ai_keyless;
                    s.settings_snapshot.ai_credential_account = saved.ai_credential_account;
                }
                if s.workspace_tools_open {
                    s.overlay_feedback = Some(message);
                }
                cx.notify();
            });
        })
        .detach();
        *self.notice.lock() = tr("正在保存 AI 设置…").into();
    }
}
