//! Mail notifications sent through the user's own SMTP server.
//!
//! The server settings are stored next to the job library, the password only in the system
//! keychain. Credentials are never sent over an unencrypted connection.
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use lettre::{
    AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor,
    message::{Attachment, Mailbox, MultiPart, SinglePart, header::ContentType},
    transport::smtp::{
        authentication::Credentials,
        client::{Certificate, Tls, TlsParameters},
    },
};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};

use super::library::Library;
use crate::{
    config::keyring,
    i18n::{tf, tr},
    local_file::read_limited,
};

const MAX_RECIPIENTS: usize = 50;
const MAX_ADDRESS: usize = 320;
const MAX_CERTIFICATE: u64 = 1024 * 1024;
/// Many servers refuse messages above 25 MB, and base64 adds a third.
const MAX_ATTACHED: u64 = 18 * 1024 * 1024;
const MAX_FILES: usize = 200;
const TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Security {
    /// TLS from the first byte, usually on port 465.
    #[default]
    Tls,
    /// A plain connection that must upgrade before anything else is sent, usually on port 587.
    StartTls,
    /// No encryption. Only for relays that need no sign-in.
    None,
}

impl Security {
    pub const ALL: [Self; 3] = [Self::Tls, Self::StartTls, Self::None];

    pub fn label(self) -> &'static str {
        match self {
            Self::Tls => "TLS",
            Self::StartTls => "STARTTLS",
            Self::None => tr("不加密"),
        }
    }

    pub fn port(self) -> u16 {
        match self {
            Self::Tls => 465,
            Self::StartTls => 587,
            Self::None => 25,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Server {
    pub host: String,
    pub port: u16,
    pub security: Security,
    pub username: String,
    pub from: String,
    /// A PEM file for servers whose certificate is not publicly trusted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca: Option<PathBuf>,
}

impl Server {
    /// # Errors
    /// Returns an error that names the first setting to correct.
    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.host.is_empty()
                && self.host.len() <= 253
                && self
                    .host
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':')),
            tr("请填写有效的邮件服务器地址")
        );
        ensure!(self.port > 0, tr("请填写邮件服务器端口"));
        address(&self.from).context(tr("发件人地址无效"))?;
        ensure!(
            self.username.len() <= MAX_ADDRESS && !self.username.chars().any(char::is_control),
            tr("邮件用户名无效")
        );
        ensure!(
            self.security != Security::None || self.username.is_empty(),
            tr("登录邮件服务器需要使用 TLS 或 STARTTLS，以免密码明文传输")
        );
        Ok(())
    }

    fn slot(&self) -> String {
        format!("{}@{}:{}", self.username, self.host, self.port)
    }
}

fn address(text: &str) -> Result<Mailbox> {
    let text = text.trim();
    ensure!(
        !text.is_empty() && text.len() <= MAX_ADDRESS,
        tr("地址为空或过长")
    );
    text.parse::<Mailbox>().with_context(|| {
        tf!(
            "无法识别邮件地址 {text}",
            "Cannot recognize email address {text}"
        )
    })
}

/// Splits a list typed by the user. Commas and semicolons both separate addresses.
///
/// # Errors
/// Returns an error for the first address that is not valid.
pub fn recipients(text: &str) -> Result<Vec<String>> {
    let list = text
        .split([',', ';', '，', '；', '\n'])
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(|item| Ok(address(item)?.to_string()))
        .collect::<Result<Vec<_>>>()?;
    ensure!(
        (1..=MAX_RECIPIENTS).contains(&list.len()),
        tf!(
            "请填写 1 到 {MAX_RECIPIENTS} 个收件人",
            "Enter 1 to {MAX_RECIPIENTS} recipients"
        )
    );
    Ok(list)
}

#[derive(Clone, Debug)]
pub struct Account {
    pub server: Server,
    pub password: Option<SecretString>,
}

pub fn library() -> Result<Library> {
    Library::local("mail.json")
}

impl Account {
    /// Loads the saved server and its password.
    ///
    /// # Errors
    /// Returns an error when no server is configured or the keychain cannot be read.
    pub fn saved() -> Result<Self> {
        let server = library()?
            .load::<Option<Server>>()?
            .data
            .context(tr("尚未设置邮件服务器"))?;
        Self {
            server,
            password: None,
        }
        .with_saved_password()
    }

    /// Fills in the stored password when none was typed.
    ///
    /// # Errors
    /// Returns an error when a password is needed and none is stored for this server.
    pub fn with_saved_password(mut self) -> Result<Self> {
        if self.password.is_none() && !self.server.username.is_empty() {
            let saved = keyring::get_mail_password(&self.server.slot())
                .context(tr("无法从系统密钥库读取邮件密码"))?;
            self.password = Some(saved.context(tr("请填写邮件密码"))?);
        }
        Ok(self)
    }

    /// Saves the server, and the password when a new one was typed.
    ///
    /// # Errors
    /// Returns an error when the settings are not valid or cannot be stored.
    pub fn save(self) -> Result<()> {
        self.server.validate()?;
        let _guard = keyring::credential_write_lock();
        let account = self.with_saved_password()?;
        let library = library()?;
        let mut current = library.load::<Option<Server>>()?;
        if let Some(password) = &account.password {
            keyring::set_mail_password(&account.server.slot(), password.expose_secret())?;
        }
        let old = current.data.replace(account.server.clone());
        library.save(current)?;
        if let Some(old) = old.filter(|old| old.slot() != account.server.slot()) {
            keyring::delete_mail_password(&old.slot())?;
        }
        Ok(())
    }

    async fn transport(&self) -> Result<AsyncSmtpTransport<Tokio1Executor>> {
        self.server.validate()?;
        let host = self.server.host.as_str();
        let mut tls = TlsParameters::builder(host.to_owned());
        if let Some(path) = &self.server.ca {
            let path = path.clone();
            let pem = tokio::task::spawn_blocking(move || read_limited(&path, MAX_CERTIFICATE))
                .await?
                .context(tr("无法读取邮件服务器的 CA 证书"))?;
            tls = tls.add_root_certificate(
                Certificate::from_pem(&pem).context(tr("邮件服务器的 CA 证书无效"))?,
            );
        }
        let tls = match self.server.security {
            Security::Tls => Tls::Wrapper(tls.build().context(tr("邮件 TLS 设置无效"))?),
            Security::StartTls => Tls::Required(tls.build().context(tr("邮件 TLS 设置无效"))?),
            Security::None => Tls::None,
        };
        let mut builder = AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(host)
            .port(self.server.port)
            .timeout(Some(TIMEOUT))
            .tls(tls);
        if !self.server.username.is_empty() {
            let password = self.password.as_ref().context(tr("请填写邮件密码"))?;
            builder = builder.credentials(Credentials::new(
                self.server.username.clone(),
                password.expose_secret().to_owned(),
            ));
        }
        Ok(builder.build())
    }

    /// Sends one plain text message.
    ///
    /// # Errors
    /// Returns an error when an address is not valid or the server refuses the message.
    pub async fn send(&self, letter: Letter) -> Result<()> {
        let transport = self.transport().await?;
        let mut message = Message::builder()
            .from(address(&self.server.from).context(tr("发件人地址无效"))?)
            .subject(letter.subject.replace(['\r', '\n'], " "));
        ensure!(!letter.to.is_empty(), tr("请填写收件人"));
        for to in &letter.to {
            message = message.to(address(to)?);
        }
        let mut parts = MultiPart::mixed().singlepart(SinglePart::plain(letter.text));
        for (name, bytes) in letter.files {
            let kind =
                ContentType::parse("application/octet-stream").context(tr("无法设置附件类型"))?;
            parts = parts.singlepart(Attachment::new(name).body(bytes, kind));
        }
        let message = message.multipart(parts).context(tr("无法生成邮件"))?;
        tokio::time::timeout(TIMEOUT * 4, transport.send(message))
            .await
            .context(tr("发送邮件超时"))?
            .context(tr("邮件服务器拒绝了请求"))?;
        Ok(())
    }
}

#[derive(Debug, Default)]
pub struct Letter {
    pub to: Vec<String>,
    pub subject: String,
    pub text: String,
    pub files: Vec<(String, Vec<u8>)>,
}

/// The files to attach, and the names of the ones that were left out.
pub type Collected = (Vec<(String, Vec<u8>)>, Vec<String>);

/// Reads the files below `root` for attaching. Returns the ones that fit and the names of the
/// ones left out.
///
/// # Errors
/// Returns an error when a folder or file cannot be read.
#[expect(
    clippy::disallowed_methods,
    reason = "the caller runs this on a blocking thread"
)]
pub fn collect(root: &Path) -> Result<Collected> {
    let mut pending = vec![root.to_owned()];
    let mut paths = Vec::new();
    while let Some(folder) = pending.pop() {
        for entry in std::fs::read_dir(&folder).context(tr("无法读取任务输出目录"))? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                pending.push(entry.path());
            } else if kind.is_file() {
                paths.push(entry.path());
            }
            if paths.len() + pending.len() > MAX_FILES {
                bail!(tf!(
                    "任务输出超过 {MAX_FILES} 个文件，未添加附件",
                    "The job wrote more than {MAX_FILES} files, so none were attached"
                ));
            }
        }
    }
    paths.sort();
    let mut left = MAX_ATTACHED;
    let (mut files, mut skipped) = (Vec::new(), Vec::new());
    for path in paths {
        let name = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .components()
            .map(|part| part.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("-");
        let size = path.metadata()?.len();
        if size > left {
            skipped.push(name);
            continue;
        }
        let bytes = read_limited(&path, left)?;
        left = left.saturating_sub(bytes.len() as u64);
        files.push((name, bytes));
    }
    Ok((files, skipped))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server() -> Server {
        Server {
            host: "smtp.example.test".into(),
            port: 465,
            from: "Tabula <tabula@example.test>".into(),
            ..Server::default()
        }
    }

    #[test]
    fn test_should_refuse_credentials_without_encryption() {
        let mut item = server();
        assert!(item.validate().is_ok());
        item.security = Security::None;
        assert!(item.validate().is_ok());
        item.username = "tabula".into();
        assert!(item.validate().is_err());
        item.security = Security::StartTls;
        assert!(item.validate().is_ok());
        item.host = "smtp example".into();
        assert!(item.validate().is_err());
    }

    #[test]
    fn test_should_split_and_check_recipients() -> Result<()> {
        assert_eq!(
            recipients("a@example.test; 小陈 <b@example.test>，c@example.test")?.len(),
            3
        );
        assert!(recipients("").is_err());
        assert!(recipients("a@example.test, nobody").is_err());
        assert!(recipients("a@example.test\r\nBcc: x").is_err());
        Ok(())
    }

    #[test]
    #[expect(
        clippy::disallowed_methods,
        clippy::disallowed_types,
        reason = "the test prepares files synchronously"
    )]
    fn test_should_collect_step_files_and_name_the_ones_that_do_not_fit() -> Result<()> {
        let root = tempfile::tempdir()?;
        std::fs::create_dir(root.path().join("01"))?;
        std::fs::write(root.path().join("01/result.csv"), "id\n1\n")?;
        std::fs::File::create(root.path().join("big.sql"))?.set_len(MAX_ATTACHED + 1)?;
        let (files, skipped) = collect(root.path())?;
        assert_eq!(files, [("01-result.csv".to_owned(), b"id\n1\n".to_vec())]);
        assert_eq!(skipped, ["big.sql"]);
        Ok(())
    }
}
