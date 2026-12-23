use anyhow::{Context, Result};
use mongodb::bson::{Binary, doc, oid::ObjectId, spec::BinarySubtype};
use tempfile::tempdir;
use tokio::fs;
use tokio_util::sync::CancellationToken;

use super::{Bucket, Upload};
use crate::studio::checks::temporary;

#[test]
fn test_should_reject_ambiguous_gridfs_collection_names() {
    for name in [
        "",
        "a..b",
        "..",
        "a$b",
        "system",
        "/tmp",
        " a",
        "bad\nname",
        &"x".repeat(121),
    ] {
        assert!(Bucket::try_from(name).is_err(), "{name}");
    }
    for name in ["fs", "media.images", "费用-2026", "uploads_v2"] {
        assert_eq!(
            Bucket::try_from(name).ok().as_ref().map(Bucket::name),
            Some(name)
        );
    }
}

#[tokio::test]
#[ignore = "requires the disposable MongoDB from make test-docker"]
async fn test_should_manage_live_gridfs_revisions_and_verify_binary_integrity() -> Result<()> {
    let db = temporary().await?;
    let bucket = Bucket::try_from(format!("qa_{}", ObjectId::new().to_hex()).as_str())?;
    let files = bucket.files(&db)?;
    let chunks = bucket.chunks(&db)?;
    let dir = tempdir()?;
    let source = dir.path().join("小 样.bin");
    let dest = dir.path().join("out.bin");
    let name = "样本[1].bin";
    let cancel = CancellationToken::new();
    let bytes = (0..671_437).map(|i| (i % 251) as u8).collect::<Vec<_>>();
    fs::write(&source, &bytes).await?;
    let upload = Upload::inspect(source.clone(), &cancel).await?;
    assert_eq!(upload.name, "小 样.bin");
    assert!(
        upload
            .save(&db, &bucket, name, true, &cancel)
            .await
            .is_err()
    );
    assert!(bucket.list(&db, "", 0, &cancel).await?.items.is_empty());
    let first = upload.save(&db, &bucket, name, false, &cancel).await?;
    let second = upload.save(&db, &bucket, name, false, &cancel).await?;
    assert_ne!(first, second);
    let list = bucket.list(&db, "[1].BIN", 0, &cancel).await?;
    assert_eq!(list.items.len(), 2);
    assert!(!list.more);
    let old = list
        .items
        .iter()
        .find(|v| v.id() == first)
        .context("missing first revision")?;
    let current = list
        .items
        .iter()
        .find(|v| v.id() == second)
        .context("missing second revision")?;
    assert_eq!(old.size(), bytes.len() as u64);
    assert_eq!(old.chunks(), 3);
    assert!(!old.date().is_empty());
    assert_eq!(old.name(), name);
    assert_eq!(old.suggested_name(), "gridfs.bin");
    assert_eq!(old.sha256(), Some(upload.sha256.as_str()));
    assert_eq!(old.download(&db, dest.clone(), &cancel).await?, old.size());
    assert_eq!(fs::read(&dest).await?, bytes);
    assert!(old.rename(&db, "stale.bin", true).await.is_err());
    assert!(old.delete(&db, true).await.is_err());
    old.rename(&db, "renamed.bin", false).await?;
    assert!(old.rename(&db, "overwrite.bin", false).await.is_err());
    assert!(old.delete(&db, false).await.is_err());
    let renamed = bucket
        .list(&db, "renamed", 0, &cancel)
        .await?
        .items
        .pop()
        .context("missing rename")?;
    assert_eq!(renamed.id(), first);
    assert_eq!(renamed.suggested_name(), "renamed.bin");
    renamed.delete(&db, false).await?;
    assert_eq!(files.count_documents(doc! {}).await?, 1);
    assert_eq!(chunks.count_documents(doc! {}).await?, 3);
    fs::write(&dest, b"preserve").await?;
    let stop = cancel.child_token();
    stop.cancel();
    assert!(current.download(&db, dest.clone(), &stop).await.is_err());
    assert!(upload.save(&db, &bucket, name, false, &stop).await.is_err());
    fs::write(&source, vec![7; bytes.len()]).await?;
    assert!(
        upload
            .save(&db, &bucket, name, false, &cancel)
            .await
            .is_err()
    );
    assert_eq!(chunks.count_documents(doc! {}).await?, 3);
    let replacement = Binary {
        subtype: BinarySubtype::Generic,
        bytes: vec![7; 255 * 1024],
    };
    chunks
        .update_one(doc! {"n":1}, doc! {"$set":{"data":replacement}})
        .await?;
    let corrupt = current.download(&db, dest.clone(), &cancel).await;
    assert!(corrupt.is_err_and(|e| e.to_string().contains("校验")));
    assert_eq!(fs::read(&dest).await?, b"preserve");
    current.delete(&db, false).await?;
    assert_eq!(chunks.count_documents(doc! {}).await?, 0);
    fs::write(&source, []).await?;
    let empty = Upload::inspect(source, &cancel).await?;
    empty.save(&db, &bucket, "empty", false, &cancel).await?;
    let file = bucket
        .list(&db, "", 0, &cancel)
        .await?
        .items
        .pop()
        .context("missing empty revision")?;
    assert_eq!(file.download(&db, dest.clone(), &cancel).await?, 0);
    assert_eq!(fs::metadata(&dest).await?.len(), 0);
    file.delete(&db, false).await?;
    files.drop().await?;
    chunks.drop().await?;
    Ok(())
}
