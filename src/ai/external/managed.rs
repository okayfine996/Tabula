//! The programs of an agent that Tabula installs itself, so that nothing else has to be on the
//! computer.
//!
//! ```text
//!  nodejs.org ─▶ Node.js ─┐
//!  npm ────────▶ adapter ─┼─ size and digest ─▶ unpack ─▶ <data>/agents/<agent>-<versions>
//!  npm ────────▶ vendor ──┘
//! ```
//!
//! The versions and the digests are part of this program. So it only runs what was tested, also if
//! a download was changed on its way or at its source. The programs stay apart from others on the
//! computer, and the folder of another version goes when this one is complete.
mod files;

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use reqwest::{Client, redirect::Policy};
use sha2::{Digest, Sha256, Sha512};
use tokio::{
    fs::{File, create_dir_all},
    io::AsyncWriteExt as _,
    sync::{Mutex, watch},
    task::spawn_blocking,
};
use tokio_util::sync::CancellationToken;

use self::files::{Part, clear, put};
use super::{Adapter, Kind, claude, codex};
use crate::{
    config::dirs::project_dirs,
    db::value::hex_bytes,
    i18n::{tf, tr},
};

const NODE: &str = "24.24.0";
const CONNECT_LIMIT: Duration = Duration::from_secs(20);
/// The longest silence of a server.
const READ_LIMIT: Duration = Duration::from_secs(60);
const MEGABYTE: u64 = 1_000_000;

/// Only one installation or removal at a time.
static BUSY: Mutex<()> = Mutex::const_new(());

/// A file to download, which has to have exactly this size and digest.
#[derive(Clone, Copy, Debug)]
struct Sum {
    bytes: u64,
    digest: Hash,
}

/// The digests as their publishers write them.
#[derive(Clone, Copy, Debug)]
enum Hash {
    /// Hexadecimal, from `SHASUMS256.txt` of Node.js.
    Sha256(&'static str),
    /// Base64, from the registry of npm.
    Sha512(&'static str),
}

/// The files for one system. The names are those of the publishers.
#[derive(Clone, Copy, Debug)]
struct Platform {
    os: &'static str,
    arch: &'static str,
    node_name: &'static str,
    node: Sum,
    /// What npm calls the system.
    npm_name: &'static str,
    /// The folder in the package of Codex.
    triple: &'static str,
    codex: Sum,
    claude: Sum,
}

const fn sha256(bytes: u64, digest: &'static str) -> Sum {
    Sum {
        bytes,
        digest: Hash::Sha256(digest),
    }
}

const fn sha512(bytes: u64, digest: &'static str) -> Sum {
    Sum {
        bytes,
        digest: Hash::Sha512(digest),
    }
}

/// A package of npm that is the same on every system.
#[derive(Clone, Copy, Debug)]
struct Module {
    name: &'static str,
    version: &'static str,
    sum: Sum,
}

/// The adapter holds everything that it needs beside Codex.
const CODEX_MODULES: [Module; 1] = [Module {
    name: codex::PACKAGE.0,
    version: codex::PACKAGE.1,
    sum: sha512(
        483_396,
        "OXeyd7mG8ZOIGGiW+ZwoW6G6Exm1VC/+UH9gVGKa/PwH50fY4e3zTCccPgpFhYVDs1CbfC7cJIQTdE+M0FyPNg==",
    ),
}];

const CLAUDE_SDK: &str = "@anthropic-ai/claude-agent-sdk";
const CLAUDE_VERSION: &str = "0.3.355";
const CLAUDE_MODULES: [Module; 5] = [
    Module {
        name: claude::PACKAGE.0,
        version: claude::PACKAGE.1,
        sum: sha512(
            1_019_363,
            "q8WvXvC+k6AbGw42kZhDe05TSTZ6PlADdm2OAblvc8RBarMNDTuv3ck0i1QEEAqTHgMkKqExh2tk/\
             KzudGTz9g==",
        ),
    },
    Module {
        name: "@agentclientprotocol/sdk",
        version: "2.15.0",
        sum: sha512(
            768_657,
            "mB6TH8bRutv8sIO6/nfUzPbTGU+8wYgrK/\
             YCl77CZppBw+LJngYIWVqho5W5ZdkUc7gApjw973HrRIAwfu6Cbg==",
        ),
    },
    Module {
        name: CLAUDE_SDK,
        version: CLAUDE_VERSION,
        sum: sha512(
            1_716_941,
            "17eq37sz6AMnrKjmIcFA840LZX6lUFTYk2NGNtoKPH9zwTeKXs7GkROWNV7lpC8ipIfGERQ/\
             ZhNA8YwKsyfyxQ==",
        ),
    },
    Module {
        name: "diff",
        version: "9.0.0",
        sum: sha512(
            152_500,
            "svtcdpS8CgJyqAjEQIXdb3OjhFVVYjzGAPO8WGCmRbrml64SPw/jJD4GoE98aR7r25A0XcgrK3F02yw9R/\
             vhQw==",
        ),
    },
    Module {
        name: "zod",
        version: "4.6.7",
        sum: sha512(
            1_141_941,
            "g8W2D2kU6a8untc053fX1uVBKzM7yqAxW/\
             3zwk83+6RyF2+SKOuV+c0wBDhUwzV1PaGapmZH+rmcUzPf+3CGwg==",
        ),
    },
];

const PLATFORMS: [Platform; 6] = [
    Platform {
        os: "macos",
        arch: "aarch64",
        node_name: "darwin-arm64.tar.gz",
        node: sha256(
            53_188_409,
            "a729e07b7a04780eaf657544ab0a6d6c25a64a06f835cbc4caf50d9fe4126e14",
        ),
        npm_name: "darwin-arm64",
        triple: "aarch64-apple-darwin",
        codex: sha512(
            147_801_584,
            "19IG8fNGmwNPqdkP9EusfDJKCP1iexr+WqpgUMSBD5fSstK25p4G+g4w43G1Mlu286PI+nFEDWyA1bjVSTxAJA==",
        ),
        claude: sha512(
            160_521_651,
            "QSh2J//lY2glxWW7OZrlDVuOgD1uoZkofdz8qsmFEMGHgyuJzR/ulPp9qngD43EotkRbdiPqywRLHqZmBvtGjA==",
        ),
    },
    Platform {
        os: "macos",
        arch: "x86_64",
        node_name: "darwin-x64.tar.gz",
        node: sha256(
            54_598_457,
            "584e8ea7a28ae61bd74d550c23883026b6febf7c0def35588a0ff62128875272",
        ),
        npm_name: "darwin-x64",
        triple: "x86_64-apple-darwin",
        codex: sha512(
            159_255_419,
            "ActayWiZ1sOVQCZkZEMFzRB5eEYi8Baiesav+QLZSkwjH8ZTPMRVVM/9mRkHRXv0LYdsjYrEr8okKSPNiqmHCA==",
        ),
        claude: sha512(
            159_626_953,
            "rqrXcJsK7VEICMDGyyafbJzHvpYgY/NQn6y1ZwOBLZiVZdZUyPHOMPCS/nTQCNrnLRvhukvHzfN5Fs09exhRrQ==",
        ),
    },
    Platform {
        os: "linux",
        arch: "x86_64",
        node_name: "linux-x64.tar.gz",
        node: sha256(
            58_536_341,
            "dde10a3a9dc4b3a942ecd0aef322dd9ed3ad869eebe7988cfba8101efd6ea937",
        ),
        npm_name: "linux-x64",
        triple: "x86_64-unknown-linux-musl",
        codex: sha512(
            163_489_578,
            "J4NDVus5omTCK+onN+a8KFUcXmP2ddc3FB/FPikrGQfIU5eJyMZ/5gu5bvp49+9pbbvx2YwO6VDMqmT+arcyQg==",
        ),
        claude: sha512(
            165_695_752,
            "BAY9OFThLVV2U+m1PLFkYsOiifrV83pM5zBfANZ8GPKkTyyKGG0gOb1tJLhJvYdosL0AlkjwQ8zkmdLvk8YAEg==",
        ),
    },
    Platform {
        os: "linux",
        arch: "aarch64",
        node_name: "linux-arm64.tar.gz",
        node: sha256(
            58_151_492,
            "b6f6681e3560e4d61ffbcd6686e25640624276f4b6b28015647bbeee0fb9a5a8",
        ),
        npm_name: "linux-arm64",
        triple: "aarch64-unknown-linux-musl",
        codex: sha512(
            165_824_016,
            "8biBqj5XLrjfB1PKB5/WlZjKUGhQ8koRBVi5CIRwg97ZXlcd039vizJ3gOfr/3z/0sUaI+9Rx8GVEtS+fsQ5sA==",
        ),
        claude: sha512(
            170_239_466,
            "jWqtzC2hGof1E0xSt5j8t0lpjmApx5vLRuRxDKcqvlb0cdoF8v25Zy6Cp4AAk8Y5USHQHj7VmbWOuso4vH6K/g==",
        ),
    },
    Platform {
        os: "windows",
        arch: "x86_64",
        node_name: "win-x64.zip",
        node: sha256(
            37_858_374,
            "97cde0e6f2bfc44422cdb37ea507ca06f257b8bd70852ee532d44684e46561fc",
        ),
        npm_name: "win32-x64",
        triple: "x86_64-pc-windows-msvc",
        codex: sha512(
            173_135_347,
            "d2lvL89PG2IqUOoF66EeGOUP9swhXcXDrjcEUqf0oEwa6jUWbGGpi6pnZWugr4UsqsHNcPgMlA5JnHINRH6g0Q==",
        ),
        claude: sha512(
            168_588_640,
            "RIW7S1ifY32aJZrgc3uDxj4PCCidfs7naI7x+EEMN/4FDnySTpqhi7UirKVYIc3ePND7o1oouZ1WwAAsynkR7w==",
        ),
    },
    Platform {
        os: "windows",
        arch: "aarch64",
        node_name: "win-arm64.zip",
        node: sha256(
            33_985_219,
            "e182bd1026a6811c5ef22d8380dcc0bbb78006f752ee911f830f9b418e0da22f",
        ),
        npm_name: "win32-arm64",
        triple: "aarch64-pc-windows-msvc",
        codex: sha512(
            160_998_024,
            "Xgm/yL/aXoyP3AGMPKCGf7n0MK6svAjEr9KZCjodbGnhESTLEpxgw13Qotc4swycbqmRVLOTMvArq/jrVOFbcw==",
        ),
        claude: sha512(
            169_688_738,
            "EkXDRKLvsR9q+FtChqSSADFUsx9yjlWstl0Yq8e+7ZnzxemZ/GS+jjx1MG5rTHeyYAY4j/F61GTzoNYi4jNoiQ==",
        ),
    },
];

/// How far an installation is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Progress {
    /// Megabytes that have arrived, of all.
    Loading {
        done: u64,
        all: u64,
    },
    Unpacking,
}

#[derive(Clone, Debug)]
struct Download {
    part: Part,
    address: String,
    sum: Sum,
}

fn platform() -> Option<&'static Platform> {
    use std::env::consts::{ARCH, OS};

    PLATFORMS
        .iter()
        .find(|known| known.os == OS && known.arch == ARCH)
}

fn downloads(kind: Kind, platform: &Platform) -> Vec<Download> {
    let packed = |name: &str, file: &str| {
        let short = name.rsplit('/').next().unwrap_or(name);
        format!("https://registry.npmjs.org/{name}/-/{short}-{file}.tgz")
    };
    let npm_name = platform.npm_name;
    let (modules, vendor) = match kind {
        Kind::Claude => (
            &CLAUDE_MODULES[..],
            Download {
                part: Part::Claude,
                address: packed(&format!("{CLAUDE_SDK}-{npm_name}"), CLAUDE_VERSION),
                sum: platform.claude,
            },
        ),
        Kind::Codex => (
            &CODEX_MODULES[..],
            Download {
                part: Part::Codex,
                address: packed("@openai/codex", &format!("{}-{npm_name}", codex::VERSION)),
                sum: platform.codex,
            },
        ),
    };
    let modules = modules.iter().map(|module| Download {
        part: Part::Module(module.name),
        address: packed(module.name, module.version),
        sum: module.sum,
    });
    let node = Download {
        part: Part::Node,
        address: format!(
            "https://nodejs.org/dist/v{NODE}/node-v{NODE}-{}",
            platform.node_name
        ),
        sum: platform.node,
    };
    modules.chain([node, vendor]).collect()
}

/// The size of the downloads in megabytes, or nothing if Tabula cannot install this agent here.
pub fn size(kind: Kind) -> Option<u64> {
    Some(megabytes(all_bytes(&downloads(kind, platform()?))))
}

fn all_bytes(downloads: &[Download]) -> u64 {
    downloads.iter().map(|download| download.sum.bytes).sum()
}

fn megabytes(bytes: u64) -> u64 {
    bytes.div_ceil(MEGABYTE)
}

fn root() -> Result<PathBuf> {
    let dirs = project_dirs().context(tr("找不到用户目录"))?;
    Ok(dirs.data_local_dir().join("agents"))
}

/// What the names of the folders of an agent start with.
fn prefix(kind: Kind) -> String {
    format!("{}-", kind.key())
}

/// The versions are in the name, so another version of Tabula never takes this one for its own.
fn folder(kind: Kind, root: &Path) -> PathBuf {
    let (_, adapter) = kind.package();
    let vendor = match kind {
        Kind::Claude => CLAUDE_VERSION,
        Kind::Codex => codex::VERSION,
    };
    root.join(format!("{}{adapter}-{vendor}-{NODE}", prefix(kind)))
}

/// The agent that Tabula has installed. This blocks shortly.
pub(super) fn find(kind: Kind) -> Option<Adapter> {
    adapter(kind, &folder(kind, &root().ok()?), platform()?)
}

/// Whether Tabula has installed this agent. This blocks shortly.
pub fn is_installed(kind: Kind) -> bool {
    find(kind).is_some()
}

/// The program of the vendor that Tabula has installed. This blocks shortly.
pub fn vendor_program(kind: Kind) -> Option<PathBuf> {
    Some(find(kind)?.bundle?.program)
}

fn adapter(kind: Kind, folder: &Path, platform: &Platform) -> Option<Adapter> {
    let [node, script, program] = files(kind, folder, platform);
    let is_complete = [&node, &script, &program].iter().all(|file| file.is_file());
    is_complete.then_some(Adapter {
        kind,
        program: node,
        bundle: Some(Bundle { script, program }),
        selection: Default::default(),
    })
}

/// Node.js, the script of the adapter and the program of the vendor.
fn files(kind: Kind, folder: &Path, platform: &Platform) -> [PathBuf; 3] {
    let own = |name: &str| match platform.os {
        "windows" => format!("{name}.exe"),
        _ => name.to_owned(),
    };
    let (package, _) = kind.package();
    let vendor = folder.join("vendor");
    [
        folder.join("node").join(own("node")),
        folder
            .join("node_modules")
            .join(package)
            .join("dist")
            .join("index.js"),
        match kind {
            Kind::Claude => vendor.join(own("claude")),
            Kind::Codex => vendor.join(platform.triple).join("bin").join(own("codex")),
        },
    ]
}

/// What [`Adapter::program`] is started with when Tabula has installed it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Bundle {
    pub(super) script: PathBuf,
    /// The program of the vendor, which the adapter starts.
    pub(super) program: PathBuf,
}

/// Downloads and unpacks the agent. Nothing is left behind if it fails or is stopped.
///
/// # Errors
/// Returns an error if there is no such agent for this computer, if a download fails or is not the
/// expected file, or if the files cannot be written.
pub async fn install(
    kind: Kind,
    progress: &watch::Sender<Progress>,
    stop: &CancellationToken,
) -> Result<()> {
    let platform = platform().context(tr("Tabula 不能在这台电脑上安装此 Agent"))?;
    let _only = BUSY.try_lock().context(tr("正在安装，请稍候"))?;
    let client = Client::builder()
        .https_only(true)
        .redirect(Policy::limited(3))
        .connect_timeout(CONNECT_LIMIT)
        .read_timeout(READ_LIMIT)
        .user_agent("Tabula")
        .build()?;
    let root = root()?;
    install_in(
        kind,
        &root,
        &client,
        &downloads(kind, platform),
        progress,
        stop,
    )
    .await?;
    ensure!(
        adapter(kind, &folder(kind, &root), platform).is_some(),
        tr("下载的内容不完整，请重试")
    );
    Ok(())
}

async fn install_in(
    kind: Kind,
    root: &Path,
    client: &Client,
    downloads: &[Download],
    progress: &watch::Sender<Progress>,
    stop: &CancellationToken,
) -> Result<()> {
    let unwritable = || tr("无法写入 Agent 的程序，请检查磁盘空间");
    create_dir_all(root).await.with_context(unwritable)?;
    // In the same folder, so that the last step is only a new name.
    let work = tempfile::Builder::new().prefix(".new-").tempdir_in(root);
    let work = work.with_context(unwritable)?;
    let all = all_bytes(downloads);
    let mut before = 0;
    let mut archives = Vec::with_capacity(downloads.len());
    for (index, download) in downloads.iter().enumerate() {
        let file = work.path().join(format!("{index}.download"));
        let tell = |bytes: u64| {
            progress.send_replace(Progress::Loading {
                done: megabytes(before + bytes),
                all: megabytes(all),
            });
        };
        tokio::select! {
            biased;
            () = stop.cancelled() => bail!(tr("已取消安装")),
            loaded = load(client, download, &file, tell) => loaded?,
        }
        before += download.sum.bytes;
        archives.push((download.part, file));
    }
    progress.send_replace(Progress::Unpacking);
    let folder = folder(kind, root);
    spawn_blocking(move || put(&folder, &prefix(kind), work.path(), &archives))
        .await?
        .with_context(unwritable)
}

/// Removes what [`install`] has put on the computer. The login of the user is not part of it.
///
/// # Errors
/// Returns an error if a file cannot be removed.
pub async fn remove(kind: Kind) -> Result<()> {
    let _only = BUSY.try_lock().context(tr("正在安装，请稍候"))?;
    let root = root()?;
    spawn_blocking(move || clear(&root, &prefix(kind)))
        .await?
        .context(tr("无法删除 Agent 的程序"))
}

/// Writes a download to `file` while it checks the size and the digest.
async fn load(client: &Client, download: &Download, file: &Path, tell: impl Fn(u64)) -> Result<()> {
    let host = reqwest::Url::parse(&download.address)?;
    let host = host.host_str().unwrap_or_default().to_owned();
    let failed = || {
        tf!(
            "无法从 {host} 下载，请检查网络后重试",
            "Could not download from {host}. Check your connection and try again"
        )
    };
    let wrong = || {
        tf!(
            "从 {host} 下载的文件与预期不符，没有安装",
            "The file from {host} is not the expected one and was not installed"
        )
    };
    let response = client.get(&download.address).send().await;
    let mut response = response
        .and_then(reqwest::Response::error_for_status)
        .with_context(failed)?;
    let mut target = File::create(file).await?;
    let mut digest = Digester::of(download.sum.digest);
    let mut bytes = 0_u64;
    tell(0);
    while let Some(chunk) = response.chunk().await.with_context(failed)? {
        bytes = bytes.saturating_add(u64::try_from(chunk.len())?);
        ensure!(bytes <= download.sum.bytes, wrong());
        digest.add(&chunk);
        target.write_all(&chunk).await?;
        tell(bytes);
    }
    target.flush().await?;
    ensure!(
        bytes == download.sum.bytes && digest.is(download.sum.digest),
        wrong()
    );
    Ok(())
}

enum Digester {
    Sha256(Sha256),
    Sha512(Sha512),
}

impl Digester {
    fn of(hash: Hash) -> Self {
        match hash {
            Hash::Sha256(_) => Self::Sha256(Sha256::new()),
            Hash::Sha512(_) => Self::Sha512(Sha512::new()),
        }
    }

    fn add(&mut self, bytes: &[u8]) {
        match self {
            Self::Sha256(digest) => digest.update(bytes),
            Self::Sha512(digest) => digest.update(bytes),
        }
    }

    fn is(self, expected: Hash) -> bool {
        match (self, expected) {
            (Self::Sha256(digest), Hash::Sha256(known)) => hex_bytes(&digest.finalize()) == known,
            (Self::Sha512(digest), Hash::Sha512(known)) => {
                STANDARD.encode(digest.finalize()) == known
            }
            _ => false,
        }
    }
}

#[cfg(test)]
pub mod testing {
    use tokio::fs::{create_dir_all, write};

    use super::*;

    /// Puts empty files where the programs would be.
    pub async fn pretend(kind: Kind) -> Result<()> {
        let platform = platform().context("no agent for this computer")?;
        for file in files(kind, &folder(kind, &root()?), platform) {
            create_dir_all(file.parent().context("no folder")?).await?;
            write(file, "").await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    #[cfg(unix)]
    use tokio::fs::metadata;
    use tokio::{fs::read_to_string, io::AsyncReadExt as _, net::TcpListener};

    use super::{
        super::check,
        files::tests::{names, tarball},
        *,
    };

    /// Serves the files by their path until the test ends.
    async fn serve(files: HashMap<String, Vec<u8>>) -> Result<String> {
        let server = TcpListener::bind("127.0.0.1:0").await?;
        let address = format!("http://{}", server.local_addr()?);
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = server.accept().await {
                let mut request = vec![0; 4096];
                let length = socket.read(&mut request).await.unwrap_or_default();
                let request = String::from_utf8_lossy(&request[..length]).into_owned();
                let path = request.split(' ').nth(1).unwrap_or_default();
                let (status, body) = match files.get(path) {
                    Some(body) => ("200 OK", body.as_slice()),
                    None => ("404 Not Found", &b""[..]),
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                // A reader that stops early closes the connection.
                let _ = socket.write_all(head.as_bytes()).await;
                let _ = socket.write_all(body).await;
            }
        });
        Ok(address)
    }

    fn sum(body: &[u8]) -> Result<Sum> {
        Ok(Sum {
            bytes: u64::try_from(body.len())?,
            digest: Hash::Sha512(STANDARD.encode(Sha512::digest(body)).leak()),
        })
    }

    /// The downloads, with programs that only hold their own names.
    async fn offered(kind: Kind) -> Result<Vec<Download>> {
        let codex = format!("package/vendor/{}/bin/codex", unix().triple);
        let (package, _) = kind.package();
        let mut files = vec![
            (Part::Module(package), tarball(&["package/dist/index.js"])?),
            (
                Part::Node,
                tarball(&["node-v1/bin/node", "node-v1/bin/npm"])?,
            ),
        ];
        files.push(match kind {
            Kind::Claude => (Part::Claude, tarball(&["package/claude", "package/x"])?),
            Kind::Codex => (
                Part::Codex,
                tarball(&[&codex, "package/vendor/../../../evil"])?,
            ),
        });
        let named = files.iter().enumerate();
        let named = named.map(|(index, (_, body))| (format!("/{index}"), body.clone()));
        let address = serve(named.collect()).await?;
        let mut downloads = Vec::new();
        for (index, (part, body)) in files.iter().enumerate() {
            downloads.push(Download {
                part: *part,
                address: format!("{address}/{index}"),
                sum: sum(body)?,
            });
        }
        Ok(downloads)
    }

    fn unix() -> &'static Platform {
        &PLATFORMS[0]
    }

    #[tokio::test]
    async fn test_should_install_what_is_needed_and_remove_another_version() -> Result<()> {
        let outer = tempfile::tempdir()?;
        let root = outer.path().join("a").join("agents");
        create_dir_all(root.join("codex-acp-0.1.0").join("node")).await?;
        create_dir_all(root.join("other")).await?;
        let client = Client::builder().no_proxy().build()?;
        let (tell, progress) = watch::channel(Progress::Unpacking);
        let stop = CancellationToken::new();
        // The second time replaces the first, and the other agent stays.
        for kind in [Kind::Codex, Kind::Claude, Kind::Codex] {
            let downloads = offered(kind).await?;
            install_in(kind, &root, &client, &downloads, &tell, &stop).await?;
        }
        assert_eq!(*progress.borrow(), Progress::Unpacking);

        let all = [Kind::Claude, Kind::Codex].map(|kind| folder(kind, &root));
        let mut expected = Vec::new();
        for own in &all {
            let name = own.file_name().context("no name")?;
            expected.push(name.to_string_lossy().into_owned());
            assert_eq!(names(&own.join("node"))?, ["node"]);
        }
        expected.push("other".to_owned());
        assert_eq!(names(&root)?, expected);
        let [claude, codex] = &all;
        assert_eq!(names(&claude.join("vendor"))?, ["claude"]);
        assert_eq!(names(&codex.join("vendor"))?, [unix().triple]);
        assert_eq!(names(outer.path())?, ["a"]);
        assert!(adapter(Kind::Claude, claude, unix()).is_some());
        let codex = adapter(Kind::Codex, codex, unix()).context("not complete")?;
        assert_eq!(read_to_string(&codex.program).await?, "node-v1/bin/node");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;

            let mode = metadata(&codex.program).await?.permissions().mode();
            assert_eq!(mode & 0o777, 0o755);
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_should_leave_nothing_behind_when_an_installation_fails() -> Result<()> {
        let root = tempfile::tempdir()?;
        let client = Client::builder().no_proxy().build()?;
        let (tell, _progress) = watch::channel(Progress::Unpacking);
        let good = offered(Kind::Codex).await?;
        let [mut changed, mut longer, mut shorter, mut missing] = [(); 4].map(|()| good.clone());
        changed[2].sum.digest = sum(b"something else")?.digest;
        longer[1].sum.bytes -= 1;
        shorter[1].sum.bytes += 1;
        missing[0].address.push_str("-gone");
        for (downloads, reason) in [
            (changed, "预期不符"),
            (longer, "预期不符"),
            (shorter, "预期不符"),
            (missing, "无法从 127.0.0.1 下载"),
        ] {
            let stop = CancellationToken::new();
            let result =
                install_in(Kind::Codex, root.path(), &client, &downloads, &tell, &stop).await;
            let error = result.err().context("installed")?;
            assert!(format!("{error:#}").contains(reason), "{error:#}");
            assert!(names(root.path())?.is_empty());
        }
        let stop = CancellationToken::new();
        stop.cancel();
        let result = install_in(Kind::Codex, root.path(), &client, &good, &tell, &stop).await;
        assert!(result.is_err());
        assert!(names(root.path())?.is_empty());
        Ok(())
    }

    #[test]
    fn test_should_only_download_from_the_publishers() {
        let known = ["https://nodejs.org/dist/", "https://registry.npmjs.org/"];
        for platform in &PLATFORMS {
            for download in Kind::ALL.map(|kind| downloads(kind, platform)).concat() {
                let address = &download.address;
                assert!(
                    known.iter().any(|start| address.starts_with(start)),
                    "{address}"
                );
            }
        }
    }

    /// Loads about 400 MB, starts both agents, and removes them. `scripts/agent-tests.py` runs it.
    #[tokio::test]
    #[ignore = "downloads the programs"]
    async fn live_managed_agents_should_install_start_and_go() -> Result<()> {
        for kind in Kind::ALL {
            let (tell, progress) = watch::channel(Progress::Unpacking);
            install(kind, &tell, &CancellationToken::new()).await?;
            assert_eq!(*progress.borrow(), Progress::Unpacking);
            let adapter = Adapter::find(kind, None).context("not found")?;
            assert!(adapter.bundle.is_some());
            check(&adapter).await?;
            remove(kind).await?;
            assert!(!is_installed(kind));
        }
        Ok(())
    }
}
