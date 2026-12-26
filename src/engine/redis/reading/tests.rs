use std::time::Duration;

use redis::{Value, cmd};

use super::*;
use crate::{
    config::connection::ConnectionConfig,
    db::{DatabaseDriver, Facts},
};

/// One command of each kind that is allowed, for the data of [`fill`].
const ALLOWED: [&str; 48] = [
    "DBSIZE",
    "EXISTS s h nothing",
    "EXPIRETIME s",
    "GEODIST geo a b km",
    "GEOPOS geo a b",
    "GET s",
    "GETBIT s 1",
    "GETRANGE s 0 99",
    "HEXISTS h f1",
    "HGET h f1",
    "HGETALL h",
    "HKEYS h",
    "HLEN h",
    "HMGET h f1 f2 nothing",
    "HSCAN h 0 MATCH f* COUNT 10",
    "HSTRLEN h f1",
    "HVALS h",
    "LINDEX l -1",
    "LLEN l",
    "LRANGE l 0 99",
    "LRANGE l -10 -1",
    "MEMORY USAGE h",
    "OBJECT ENCODING h",
    "OBJECT IDLETIME h",
    "PEXPIRETIME s",
    "PTTL s",
    "SCARD set",
    "SISMEMBER set a",
    "SMEMBERS set",
    "SMISMEMBER set a b",
    "SSCAN set 0",
    "STRLEN s",
    "TTL s",
    "TYPE s",
    "XINFO STREAM x",
    "XINFO GROUPS x",
    "XLEN x",
    "XRANGE x - + COUNT 10",
    "XREVRANGE x + - COUNT 10",
    "ZCARD z",
    "ZCOUNT z -inf +inf",
    "ZMSCORE z a b",
    "ZRANGE z 0 9 REV WITHSCORES",
    "ZRANK z a",
    "ZREVRANGE z 0 9 WITHSCORES",
    "ZREVRANK z a",
    "ZSCAN z 0",
    "ZSCORE z a",
];

const REFUSED: [&str; 58] = [
    // They write, some of them although they look like reading.
    "SET s 1",
    "DEL s",
    "GETDEL s",
    "GETEX s EX 1",
    "GETSET s 1",
    "PFCOUNT hll",
    "SORT l STORE l2",
    "ZRANGESTORE z2 z 0 -1",
    "GEORADIUS geo 0 0 1 km STORE x",
    "EXPIRE s 1",
    "RENAME s s2",
    "XADD x * a 1",
    "XREADGROUP GROUP g c STREAMS x >",
    "FLUSHALL",
    "COPY s s2",
    "RESTORE k 0 x",
    "PUBLISH c hi",
    // Scripts, sessions and the server.
    "EVAL \"return 1\" 0",
    "EVAL_RO \"return 1\" 0",
    "FCALL_RO f 0",
    "MULTI",
    "SELECT 1",
    "AUTH x",
    "CONFIG GET requirepass",
    "CLIENT LIST",
    "ACL LIST",
    "DEBUG SLEEP 1",
    "MONITOR",
    "SUBSCRIBE c",
    "SHUTDOWN",
    "MODULE LIST",
    "SLOWLOG GET",
    "INFO",
    // They can stop the server for a while.
    "KEYS *",
    "SORT_RO l",
    "BITCOUNT s",
    "SINTER set set",
    "ZUNION 2 z z",
    "BLPOP l 0",
    "XREAD BLOCK 0 STREAMS x $",
    "MEMORY USAGE h SAMPLES 0",
    "XINFO STREAM x FULL",
    "OBJECT HELP",
    "MEMORY PURGE",
    // They ask for too much.
    "LRANGE l 0 -1",
    "LRANGE l 0 100",
    "LRANGE l -9223372036854775808 9223372036854775807",
    "LRANGE l 0 x",
    "ZRANGE z 0 -1",
    "ZRANGE z 0 9 BYSCORE",
    "XRANGE x - +",
    "XRANGE x - + COUNT 101",
    "GETRANGE s 0 -1",
    "HSCAN h 7",
    "HSCAN h 0 NOVALUES",
    // Not one command.
    "",
    "GET s\nDEL s",
    "GET",
];

#[test]
fn test_should_only_allow_commands_from_the_list() {
    for command in ALLOWED {
        assert!(one(command).is_ok(), "{command}: {:?}", one(command));
        assert!(one(&command.to_lowercase()).is_ok(), "{command}");
    }
    for command in REFUSED {
        assert!(one(command).is_err(), "{command}");
    }
    // Every command of the list has an example, so the live test has run all of them.
    for (name, ..) in ARGUMENTS.iter().chain(&ALSO) {
        let mut examples = ALLOWED.iter();
        assert!(
            examples.any(|example| example.split(' ').next() == Some(name)),
            "{name}"
        );
    }
}

#[test]
fn test_should_search_for_a_part_of_a_name_or_a_pattern() {
    assert_eq!(glob("cart"), "*cart*");
    assert_eq!(glob("user:*:cart"), "user:*:cart");
    assert_eq!(glob(""), "**");
}

async fn driver() -> Result<RedisDriver> {
    let uri = std::env::var("TABULA_TEST_STUDIO_URI")?;
    let config = ConnectionConfig::from_uri("test", &uri)?;
    let password = url::Url::parse(&uri)?.password().map(str::to_owned);
    RedisDriver::connect(&config, password.as_deref(), None, None).await
}

async fn fill(driver: &RedisDriver) -> Result<()> {
    driver
        .execute_sql(
            "FLUSHDB
            SET s \"text value\"
            HSET h f1 one f2 two
            RPUSH l a b c
            SADD set a b
            ZADD z 1 a 2.5 b
            XADD x * name first
            GEOADD geo 13.361389 38.115556 a 15.087269 37.502669 b
            PFADD hll a b c
            SET temporary 1 EX 1000",
        )
        .await?;
    Ok(())
}

/// The digest of everything in the database, which changes with every write.
async fn digest(driver: &RedisDriver) -> Result<String> {
    let mut connection = driver.connection().await?;
    let mut found = Vec::new();
    for key in ["s", "h", "l", "set", "z", "x", "geo", "hll", "temporary"] {
        let dump = cmd("DUMP")
            .arg(key)
            .query_async::<Option<Vec<u8>>>(&mut connection)
            .await?;
        found.push(format!("{key} {dump:?}"));
    }
    let keys = cmd("DBSIZE").query_async::<u64>(&mut connection).await?;
    Ok(format!("{keys} {}", found.join("\n")))
}

#[tokio::test]
#[ignore = "requires a disposable server from scripts/docker-tests.py"]
async fn live_reading_commands_only_read() -> Result<()> {
    let driver = driver().await?;
    fill(&driver).await?;
    let before = digest(&driver).await?;
    for command in ALLOWED {
        let read = driver.read_only_query(command, 50).await;
        ensure!(read.is_ok(), "{command}: {read:?}");
        // The server agrees that the command cannot write or wait.
        let parts = parse_commands(command)?.remove(0);
        let known = match parts[0].as_str() {
            "MEMORY" | "OBJECT" | "XINFO" => format!("{}|{}", parts[0], parts[1]),
            name => name.to_owned(),
        };
        let mut connection = driver.connection().await?;
        let info = cmd("COMMAND")
            .arg("INFO")
            .arg(known.to_lowercase())
            .query_async::<Value>(&mut connection)
            .await?;
        let flags = format!("{info:?}");
        ensure!(flags.contains("readonly"), "{command}: {flags}");
        for flag in [
            "\"write\"",
            "blocking",
            "admin",
            "may_replicate",
            "dangerous",
        ] {
            ensure!(!flags.contains(flag), "{command}: {flags}");
        }
    }
    for command in REFUSED {
        let read = driver.read_only_query(command, 50).await;
        ensure!(read.is_err(), "was not refused: {command}: {read:?}");
    }
    ensure!(digest(&driver).await? == before, "something was written");

    let read = async |command: &str| {
        let (set, more) = driver.read_only_query(command, 50).await?;
        let rows = set.rows.iter();
        let rows = rows.map(|row| row.iter().map(DbValue::display).collect::<Vec<_>>());
        anyhow::Ok((rows.collect::<Vec<_>>(), more))
    };
    ensure!(read("GET s").await? == (vec![vec!["text value".into()]], false));
    ensure!(read("GET nothing").await?.0 == [["NULL"]]);
    ensure!(read("HGETALL h").await?.0 == [["f1", "one"], ["f2", "two"]]);
    ensure!(read("HSCAN h 0 MATCH *2").await?.0 == [["f2", "two"]]);
    ensure!(read("ZRANGE z 0 9 WITHSCORES").await?.0 == [["a", "1"], ["b", "2.5"]]);
    ensure!(read("XRANGE x - + COUNT 1").await?.0[0][1] == r#"["name","first"]"#);
    ensure!(read("LRANGE s 0 1").await.is_err(), "the wrong type");

    ensure!(driver.describe_entry("0", "nothing").await? == Facts::Missing);
    let Facts::Text(facts) = driver.describe_entry("0", "h").await? else {
        bail!("no facts");
    };
    ensure!(facts.contains("hash") && facts.contains("2 个元素") && !facts.contains("one"));
    let Facts::Text(facts) = driver.describe_entry("0", "temporary").await? else {
        bail!("no facts");
    };
    ensure!(facts.contains("秒后过期"), "{facts}");
    Ok(())
}

/// Large keys and many keys must not keep the server from its other work.
#[tokio::test]
#[ignore = "requires a disposable server from scripts/docker-tests.py"]
async fn live_reading_commands_do_not_block() -> Result<()> {
    let driver = driver().await?;
    driver.execute_sql("FLUSHDB").await?;
    let mut connection = driver.connection().await?;
    // One script for everything would take longer than the driver waits.
    let make = "for i=ARGV[1],ARGV[1]+9999 do redis.call('SADD','members',i) \
                redis.call('HSET','fields',i,i) redis.call('SET','item:'..i,i) end";
    for start in (0..300_000).step_by(10_000) {
        cmd("EVAL")
            .arg(make)
            .arg(0)
            .arg(start)
            .query_async::<Value>(&mut connection)
            .await?;
    }
    let large = "redis.call('SETRANGE','text',50000000,'x') for i=1,3 do \
                 redis.call('RPUSH','heavy',string.rep('x',500000)) end";
    cmd("EVAL")
        .arg(large)
        .arg(0)
        .query_async::<Value>(&mut connection)
        .await?;
    cmd("CONFIG")
        .arg("RESETSTAT")
        .query_async::<Value>(&mut connection)
        .await?;
    for command in [
        "SMEMBERS members",
        "HGETALL fields",
        "HKEYS fields",
        "GET text",
        "LRANGE heavy 0 2",
    ] {
        ensure!(
            driver.read_only_query(command, 50).await.is_err(),
            "{command}"
        );
    }
    for command in [
        "SSCAN members 0",
        "HSCAN fields 0",
        "GETRANGE text 0 99",
        "LINDEX heavy 0",
    ] {
        let (set, _) = driver.read_only_query(command, 50).await.context(command)?;
        ensure!((1..=50).contains(&set.rows.len()), "{command}");
    }
    // A scan that finds nothing ends, and says that it has not seen everything.
    let (none, more) = driver
        .read_only_query("SSCAN members 0 MATCH nothing", 50)
        .await?;
    ensure!(none.rows.is_empty() && more);

    let found = driver.find_entries("item:29999?").await?.context("keys")?;
    ensure!(found.total == 300_004 && !found.is_whole, "{found:?}");
    let few = driver.find_entries("text").await?.context("keys")?;
    ensure!(few.names.len() <= 1);

    // The longest time that one command has kept the server busy, in microseconds.
    let stats = cmd("INFO")
        .arg("commandstats")
        .query_async::<String>(&mut connection)
        .await?;
    for line in stats.lines().filter(|line| line.starts_with("cmdstat_")) {
        let time = line.split("usec_per_call=").nth(1);
        let time = time.and_then(|rest| rest.split(',').next()?.parse::<f64>().ok());
        let limit = Duration::from_millis(20).as_micros();
        ensure!(time.is_some_and(|time| time < limit as f64), "{line}");
    }
    driver.execute_sql("FLUSHDB").await?;
    Ok(())
}
