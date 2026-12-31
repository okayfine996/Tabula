//! Connection file formats share a picker and a pair of commands in Settings.
use std::path::Path;

use super::*;

#[derive(Clone, Copy, Debug)]
enum ConnectionFile {
    Toml,
    Navicat,
    Encrypted,
}

impl ConnectionFile {
    fn name(self) -> &'static str {
        match self {
            Self::Toml => "connections.toml",
            Self::Navicat => "connections.ncx",
            Self::Encrypted => "tabula-sync.json",
        }
    }

    fn row(self, cx: &Context<Workspace>) -> Div {
        let (id, title, import, export) = match self {
            Self::Toml => ("config", "TOML", tr("导入 TOML"), tr("导出 TOML")),
            Self::Navicat => (
                "ncx",
                "Navicat (.ncx)",
                tr("导入 Navicat (.ncx)"),
                tr("导出 Navicat (.ncx)"),
            ),
            Self::Encrypted => ("bundle", tr("加密包"), tr("导入加密包"), tr("导出加密包")),
        };
        setting_row(
            title,
            "",
            row()
                .gap_2()
                .child(
                    tool(format!("{id}-import"), I::FileUp, tr("导入"))
                        .accessibility_label(import)
                        .on_click(cx.listener(move |s, _, _, cx| {
                            s.choose_connection_import(self, import, cx)
                        })),
                )
                .child(
                    tool(format!("{id}-export"), I::FileDown, tr("导出"))
                        .accessibility_label(export)
                        .on_click(
                            cx.listener(move |s, _, _, cx| s.choose_connection_export(self, cx)),
                        ),
                ),
            cx,
        )
    }
}

impl Workspace {
    fn choose_connection_export(&mut self, format: ConnectionFile, cx: &mut Context<Self>) {
        self.overlay_feedback = None;
        let receiver = cx.prompt_for_new_path(Path::new("."), Some(format.name()));
        cx.spawn(async move |this, cx| {
            let result = receiver.await;
            let _ = this.update(cx, |s, cx| match result {
                Ok(Ok(Some(path))) => match format {
                    ConnectionFile::Toml => s.export_connection_configs_to(path, cx),
                    ConnectionFile::Navicat => s.export_navicat_ncx_to(path, cx),
                    ConnectionFile::Encrypted => s.export_encrypted_connections_to(path, cx),
                },
                Ok(Ok(None)) => {}
                _ => {
                    s.overlay_feedback = Some(tr("无法打开保存窗口").into());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn choose_connection_import(
        &mut self,
        format: ConnectionFile,
        label: &'static str,
        cx: &mut Context<Self>,
    ) {
        self.overlay_feedback = None;
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(label.into()),
        });
        cx.spawn(async move |this, cx| {
            let result = receiver.await;
            let _ = this.update(cx, |s, cx| match result {
                Ok(Ok(Some(paths))) => {
                    if let Some(path) = paths.into_iter().next() {
                        match format {
                            ConnectionFile::Toml => s.import_connection_configs_from(path, cx),
                            ConnectionFile::Navicat => s.import_navicat_ncx_from(path, cx),
                            ConnectionFile::Encrypted => {
                                s.import_encrypted_connections_from(path, cx)
                            }
                        }
                    }
                }
                Ok(Ok(None)) => {}
                _ => {
                    s.overlay_feedback = Some(tr("无法打开文件选择窗口").into());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn connection_settings(&self, cx: &Context<Self>) -> Div {
        column()
            .child(section_heading(tr("连接配置")))
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr(
                        "导出 TOML 和 Navicat 文件时，密码保留在本机系统凭据库中。"
                    )),
            )
            .child(ConnectionFile::Toml.row(cx))
            .child(ConnectionFile::Navicat.row(cx))
            .child(rule().mt_1().mb_4())
            .child(section_heading(tr("加密同步")))
            .child(
                column()
                    .gap_3()
                    .pt_2()
                    .child(
                        field(tr("同步口令"), &self.fields.connection_sync_passphrase).flex_none(),
                    )
                    .child(
                        field(tr("本地同步目录"), &self.fields.connection_sync_folder).flex_none(),
                    ),
            )
            .child(setting_row(
                tr("自动同步"),
                "",
                row()
                    .gap_2()
                    .child(
                        tool("enable-sync", I::RefreshCw, tr("开启同步"))
                            .on_click(cx.listener(|s, _, _, cx| s.enable_auto_sync(cx))),
                    )
                    .child(
                        tool("disable-sync", I::CircleStop, tr("停止同步"))
                            .on_click(cx.listener(|s, _, _, cx| s.disable_auto_sync(cx))),
                    ),
                cx,
            ))
            .child(ConnectionFile::Encrypted.row(cx))
    }
}
