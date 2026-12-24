//! MongoDB users are scoped to their authentication database. Send explicit
//! role deltas so unrelated assignments and custom data remain intact.
use anyhow::{anyhow, bail};
use secrecy::ExposeSecret;

use super::*;
use crate::{
    i18n::tr,
    studio::access::accounts::{
        Account, Details, Directory, Operation, Realm, choose_name, valid_name,
    },
};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Role {
    database: String,
    name: String,
}

impl Role {
    pub fn new(database: &str, name: &str) -> Result<Self> {
        valid_name(name)?;
        valid_name(database)?;
        ensure!(
            database.len() <= 63 && !database.chars().any(|c| "/\\. \"$".contains(c)),
            tr("角色的数据库名称无效")
        );
        Ok(Self {
            database: database.to_owned(),
            name: name.to_owned(),
        })
    }

    fn from_doc(doc: &Document) -> Result<Self> {
        Self::new(doc.get_str("db")?, doc.get_str("role")?)
    }
    fn document(&self) -> Document {
        doc! {"db":&self.database,"role":&self.name}
    }
    pub fn label(&self) -> String {
        format!("{} · {}", self.database, self.name)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MongoUser {
    pub roles: Vec<Role>,
    pub mechanisms: Vec<String>,
    id: Vec<u8>,
}

impl MongoUser {
    fn read(doc: &Document) -> Result<Self> {
        let entries = doc.get_array("roles")?;
        ensure!(entries.len() <= 1024, tr("用户角色超过 1,024 个"));
        let mut roles = Vec::with_capacity(entries.len());
        for item in entries {
            roles.push(Role::from_doc(
                item.as_document().context(tr("无效角色记录"))?,
            )?);
        }
        roles.sort_unstable();
        let mechanisms = doc.get_array("mechanisms").map_or_else(
            |_| Vec::new(),
            |a| {
                a.iter()
                    .take(16)
                    .filter_map(Bson::as_str)
                    .filter(|s| s.len() <= 128)
                    .map(str::to_owned)
                    .collect()
            },
        );
        let id = doc
            .get("userId")
            .or_else(|| doc.get("_id"))
            .context(tr("用户缺少标识"))?
            .clone();
        ensure!(
            matches!(id, Bson::Binary(_) | Bson::String(_) | Bson::ObjectId(_)),
            tr("用户标识类型无效")
        );
        let id = bson::to_vec(&doc! {"id":id})?;
        Ok(Self {
            roles,
            mechanisms,
            id,
        })
    }
}

fn db_for(db: &Source, realm: &str) -> Result<Database> {
    let base = database(db)?;
    ensure!(
        realm == base.name() || realm == "admin",
        tr("只能管理当前库或 admin 的账户")
    );
    Ok(base.client().database(realm))
}

pub(in crate::studio) async fn directory(
    db: &Source,
    realm: &str,
    target: Option<&str>,
) -> Result<Directory> {
    let handle = db_for(db, realm)?;
    let status = handle
        .run_command(doc! {"connectionStatus":1,"showPrivileges":false})
        .await
        .context(tr("无法核实当前登录用户"))?;
    let identities = status
        .get_document("authInfo")?
        .get_array("authenticatedUsers")?;
    let mut mine = BTreeSet::new();
    for record in identities {
        let entry = record.as_document().context(tr("登录用户记录无效"))?;
        if entry.get_str("db")? == realm {
            mine.insert(entry.get_str("user")?);
        }
    }
    let list = handle
        .run_command(doc! {"usersInfo":1,"showCredentials":false,"showCustomData":false})
        .await
        .context(tr("读取 MongoDB usersInfo 失败，请检查 viewUser 权限"))?;
    let users = list.get_array("users")?;
    ensure!(users.len() <= 4096, tr("用户数超过 4,096"));
    let mut records = BTreeMap::new();
    for doc in users {
        let item = doc.as_document().context(tr("无效的 MongoDB 用户"))?;
        let name = item.get_str("user")?;
        valid_name(name)?;
        ensure!(item.get_str("db")? == realm, tr("用户目录与当前认证库不符"));
        records.insert(name.to_owned(), item);
    }
    let names = records.keys().cloned().collect::<Vec<_>>();
    let selected = if let Some(name) = choose_name(&names, target) {
        let record = records.get(name).context(tr("用户目录已变化"))?;
        Some(Account {
            name: name.to_owned(),
            protected: mine.contains(name) || name.starts_with("__"),
            details: Details::Mongo(MongoUser::read(record)?),
        })
    } else {
        None
    };
    Ok(Directory {
        realm: Realm::Mongo(realm.into()),
        names,
        selected,
        restriction: None,
    })
}

pub(in crate::studio) async fn apply(
    db: &Source,
    realm: &str,
    name: &str,
    operation: &Operation,
) -> Result<()> {
    let handle = db_for(db, realm)?;
    let command = match operation {
        Operation::CreateMongo { role, password } => {
            doc! {"createUser":name,"pwd":password.expose_secret(),"mechanisms":["SCRAM-SHA-256"],"roles":[role.document()]}
        }
        Operation::Grant(role) => doc! {"grantRolesToUser":name,"roles":[role.document()]},
        Operation::Revoke(role) => doc! {"revokeRolesFromUser":name,"roles":[role.document()]},
        Operation::Password(password) => doc! {"updateUser":name,"pwd":password.expose_secret()},
        Operation::Remove => doc! {"dropUser":name},
        _ => bail!(tr("不支持的 MongoDB 账户操作")),
    };
    handle.run_command(command).await.map_err(|_| {
        anyhow!(tr(
            "MongoDB 未确认该变更。请刷新并检查角色、认证库与用户管理权限"
        ))
    })?;
    Ok(())
}
