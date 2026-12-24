//! Translate validated calls to wire commands. Method options are allowlisted
//! per operation so they cannot override the target, filter or write scope.
use mongodb::bson::doc;

use super::*;
use crate::i18n::{tf, tr};

fn options(target: &mut Document, args: &[Bson], allowed: &[&str]) -> Result<()> {
    match args {
        [] => (),
        [Bson::Document(opts)] => {
            for (k, v) in opts {
                ensure!(
                    allowed.contains(&k.as_str()),
                    tf!(
                        "此操作不支持选项 {k}",
                        "This operation does not support option {k}"
                    )
                );
                ensure!(
                    !target.contains_key(k),
                    tf!("选项 {k} 重复", "Duplicate option {k}")
                );
                target.insert(k, v.clone());
            }
        }
        _ => bail!(tr("多余参数或选项不是对象")),
    }
    Ok(())
}

fn positive_integer(value: &Bson) -> bool {
    matches!(value, Bson::Int32(n) if *n>0) || matches!(value,Bson::Int64(n) if *n>0)
}

fn predicate(args: &[Bson]) -> Result<(Document, &[Bson])> {
    match args {
        [] => Ok((Document::new(), &[])),
        [Bson::Document(q), rest @ ..] => Ok((q.clone(), rest)),
        _ => bail!(tr("筛选条件必须是对象")),
    }
}

pub(super) fn database(call: Call<'_>) -> Result<Document> {
    let cmd = match (call.name, call.args.as_slice()) {
        ("getCollectionNames", []) => doc! {"listCollections":1,"nameOnly":true},
        ("getCollectionInfos", []) => doc! {"listCollections":1},
        ("getCollectionInfos", [Bson::Document(query)]) => {
            doc! {"listCollections":1,"filter":query}
        }
        ("stats", []) => doc! {"dbStats":1},
        ("serverStatus", []) => doc! {"serverStatus":1},
        ("runCommand", [Bson::Document(command)]) => command.clone(),
        _ => bail!(tr("此数据库方法或参数不受支持，请使用 JSON 命令")),
    };
    Ok(cmd)
}

pub(super) fn collection(coll: &str, call: Call<'_>) -> Result<Document> {
    let args = call.args.as_slice();
    let cmd = match (call.name, args) {
        ("find" | "findOne", _) => {
            let (filter, rest) = predicate(args)?;
            let mut query = doc! {"find":coll, "filter":filter};
            let rest = match rest {
                [Bson::Document(projection), rest @ ..] => {
                    query.insert("projection", projection);
                    rest
                }
                [Bson::Null, rest @ ..] => rest,
                rest => rest,
            };
            if call.name == "findOne" {
                query.insert("limit", 1);
                query.insert("singleBatch", true);
            }
            options(
                &mut query,
                rest,
                &[
                    "sort",
                    "hint",
                    "skip",
                    "limit",
                    "collation",
                    "batchSize",
                    "comment",
                    "maxTimeMS",
                    "allowDiskUse",
                ],
            )?;
            query
        }
        ("countDocuments", _) => count_documents(coll, args)?,
        ("count", _) => {
            let (q, rest) = predicate(args)?;
            let mut command = doc! {"count":coll,"query":q};
            options(
                &mut command,
                rest,
                &["hint", "skip", "limit", "collation", "maxTimeMS"],
            )?;
            command
        }
        ("estimatedDocumentCount", []) => doc! {"count":coll},
        ("distinct", [Bson::String(field), rest @ ..]) => {
            let (q, opts) = predicate(rest)?;
            let mut command = doc! {"distinct":coll,"key":field,"query":q};
            options(&mut command, opts, &["collation", "maxTimeMS", "comment"])?;
            command
        }
        ("aggregate", [Bson::Array(stages), opts @ ..]) => {
            ensure!(
                stages
                    .iter()
                    .all(|s| s.as_document().is_some_and(|d| d.len() == 1)),
                tr("每个聚合阶段必须是单个操作符对象")
            );
            let mut command = doc! {"aggregate":coll,"pipeline":stages.clone(),"cursor":{}};
            options(
                &mut command,
                opts,
                &[
                    "hint",
                    "allowDiskUse",
                    "collation",
                    "maxTimeMS",
                    "comment",
                    "let",
                ],
            )?;
            command
        }
        ("getIndexes" | "listIndexes", []) => doc! {"listIndexes":coll},
        ("stats", []) => doc! {"collStats":coll},
        ("drop", []) => doc! {"drop":coll},
        ("dropIndex", [name @ (Bson::String(_) | Bson::Document(_))]) => {
            doc! {"dropIndexes":coll,"index":name}
        }
        ("createIndex", [Bson::Document(key), opts @ ..]) => create_index(coll, key, opts)?,
        ("insertOne", [Bson::Document(d), opts @ ..]) => {
            let mut command = doc! {"insert":coll,"documents":[d]};
            options(&mut command, opts, &["bypassDocumentValidation", "comment"])?;
            command
        }
        ("insertMany", [Bson::Array(items), opts @ ..]) => {
            ensure!(
                !items.is_empty()
                    && items.len() <= 10_000
                    && items.iter().all(|v| v.as_document().is_some()),
                tr("insertMany 需要 1 至 10,000 个文档")
            );
            let mut command = doc! {"insert":coll,"documents":items.clone()};
            options(
                &mut command,
                opts,
                &["ordered", "bypassDocumentValidation", "comment"],
            )?;
            command
        }
        ("updateOne" | "updateMany" | "replaceOne", [Bson::Document(q), update, opts @ ..]) => {
            update_command(call.name, coll, q, update, opts)?
        }
        ("deleteOne" | "deleteMany", [Bson::Document(q), opts @ ..]) => {
            let mut op = doc! {"q":q,"limit":i32::from(call.name=="deleteOne")};
            options(&mut op, opts, &["hint", "collation"])?;
            doc! {"delete":coll,"deletes":[op]}
        }
        _ => bail!(tf!(
            "集合方法 {} 或参数无效，请检查参数或使用 JSON 命令",
            "Collection method {} or its arguments are not valid. Check the arguments or use a \
             JSON command",
            call.name
        )),
    };
    Ok(cmd)
}

fn count_documents(coll: &str, args: &[Bson]) -> Result<Document> {
    let (q, rest) = predicate(args)?;
    let mut opts = Document::new();
    options(
        &mut opts,
        rest,
        &["skip", "limit", "hint", "maxTimeMS", "collation", "comment"],
    )?;
    let mut stages = vec![doc! {"$match":q}];
    for name in ["skip", "limit"] {
        if let Some(n) = opts.remove(name) {
            ensure!(
                positive_integer(&n)
                    || name == "skip" && matches!(n, Bson::Int32(0) | Bson::Int64(0)),
                tf!(
                    "countDocuments 的 {name} 无效",
                    "Invalid {name} for countDocuments"
                )
            );
            stages.push(doc! {format!("${name}"):n});
        }
    }
    // Return a single zero for an empty match as countDocuments does.
    stages.push(doc! {"$facet":{"hits":[{"$count":"n"}]}});
    stages.push(doc! {"$project":{"n":{"$ifNull":[{"$arrayElemAt":["$hits.n",0]},0]}}});
    let mut command = doc! {"aggregate":coll,"pipeline":stages,"cursor":{}};
    command.extend(opts);
    Ok(command)
}

fn update_command(
    method: &str,
    coll: &str,
    q: &Document,
    update: &Bson,
    opts: &[Bson],
) -> Result<Document> {
    let valid = match update {
        Bson::Document(document) if method == "replaceOne" => {
            document.keys().all(|k| !k.starts_with('$'))
        }
        Bson::Document(document) => {
            !document.is_empty() && document.keys().all(|k| k.starts_with('$'))
        }
        Bson::Array(stages) => {
            method != "replaceOne"
                && !stages.is_empty()
                && stages
                    .iter()
                    .all(|s| s.as_document().is_some_and(|d| d.len() == 1))
        }
        _ => false,
    };
    ensure!(
        valid,
        tr("更新应使用操作符或管道，完整文档请使用 replaceOne")
    );
    let mut op = doc! {"q":q,"u":update,"multi":method=="updateMany"};
    options(
        &mut op,
        opts,
        &["upsert", "collation", "arrayFilters", "hint"],
    )?;
    Ok(doc! {"update":coll,"updates":[op]})
}

fn create_index(coll: &str, key: &Document, opts: &[Bson]) -> Result<Document> {
    ensure!(
        !key.is_empty() && key.len() <= 32,
        tr("索引应包含 1 至 32 个字段")
    );
    let mut spec = doc! {"key":key};
    options(
        &mut spec,
        opts,
        &[
            "name",
            "unique",
            "hidden",
            "sparse",
            "expireAfterSeconds",
            "partialFilterExpression",
            "collation",
            "weights",
            "wildcardProjection",
        ],
    )?;
    if !spec.contains_key("name") {
        let name = key
            .iter()
            .map(|(k, v)| {
                format!(
                    "{k}_{}",
                    v.as_str().map_or_else(|| v.to_string(), str::to_owned)
                )
            })
            .collect::<Vec<_>>()
            .join("_");
        spec.insert("name", name);
    }
    Ok(doc! {"createIndexes":coll,"indexes":[spec]})
}

pub(super) fn chain(cmd: &mut Document, call: Call<'_>) -> Result<()> {
    let find = cmd.contains_key("find") && !cmd.contains_key("singleBatch");
    let aggregate = cmd.contains_key("aggregate");
    ensure!(find || aggregate, tr("只有 find 或 aggregate 可以链式调用"));
    let key = if call.name == "project" {
        "projection"
    } else {
        call.name
    };
    let [arg] = call.args.as_slice() else {
        bail!(tr("游标方法需要一个参数"))
    };
    let valid = match key {
        "sort" | "projection" => find && arg.as_document().is_some(),
        "limit" | "skip" => find && matches!(arg, Bson::Int32(_) | Bson::Int64(_)),
        "batchSize" => find && positive_integer(arg),
        "collation" => arg.as_document().is_some(),
        "allowDiskUse" => arg.as_bool().is_some(),
        "hint" => matches!(arg, Bson::Document(_) | Bson::String(_)),
        "maxTimeMS" => positive_integer(arg),
        "comment" => arg.as_str().is_some(),
        _ => false,
    };
    ensure!(
        valid,
        tf!(
            "游标方法 {key} 或参数不受支持",
            "Cursor method {key} or its arguments are not supported"
        )
    );
    ensure!(
        !cmd.contains_key(key),
        tf!("游标选项 {key} 重复", "Duplicate cursor option {key}")
    );
    cmd.insert(key, arg.clone());
    Ok(())
}
