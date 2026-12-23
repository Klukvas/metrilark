//! Disposable SQLx client; coordinator owns fault preconditions and observations.
mod batch;
mod benchmark;
mod benchmark_strict;

use sqlx::{Connection, Executor, PgConnection, Row};
use std::{error::Error, time::Duration};

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error + Send + Sync>> {
    let arguments: Vec<String> = std::env::args().collect();
    let mode = arguments.get(1).map(String::as_str).unwrap_or("version");
    if mode == "version" {
        println!("sqlx=0.9.0 tokio=1.54.1");
        return Ok(());
    }
    let url = arguments.get(2).ok_or("database URL required")?;
    let parsed = url::Url::parse(url)?;
    if parsed.host_str() != Some("127.0.0.1")
        || parsed.scheme() != "postgres"
        || parsed
            .port()
            .is_none_or(|port| ![26432, 26434].contains(&port))
        || parsed.path() != "/journal"
        || parsed.password().is_some()
    {
        return Err("only disposable loopback journal fixture URLs allowed".into());
    }
    if mode == "benchmark" || mode == "benchmark-strict" {
        let batch = arguments.get(3).ok_or("batch required")?.parse()?;
        let seconds = arguments.get(4).ok_or("seconds required")?.parse()?;
        let run = arguments.get(5).ok_or("run ID required")?.parse()?;
        let result = if mode == "benchmark-strict" {
            benchmark_strict::run(url, batch, seconds, run).await?
        } else {
            benchmark::run(url, batch, seconds, run).await?
        };
        println!("{result}");
        return Ok(());
    }
    let mut connection = PgConnection::connect(url).await?;
    let pid: i32 = sqlx::query("SELECT pg_backend_pid()")
        .fetch_one(&mut connection)
        .await?
        .get(0);
    println!("{{\"pid\":{pid},\"phase\":\"connected\"}}");
    // The coordinator confirms active execution or SyncRep before sending 'abandon'.
    if mode.ends_with("commit") {
        connection.execute("BEGIN").await?;
        connection
            .execute("INSERT INTO journal.marker(id) VALUES ('sqlx_'||clock_timestamp()::text)")
            .await?;
    }
    let sql = if mode.ends_with("commit") {
        "COMMIT"
    } else {
        "SELECT pg_sleep(120)"
    };
    let mut future = Box::pin(connection.execute(sql));
    let mut input = String::new();
    tokio::select! {
        result = &mut future => { return Err(format!("query ended before abandonment: {result:?}").into()); }
        result = tokio::task::spawn_blocking(move || {
            std::io::stdin().read_line(&mut input).map(|_| input)
        }) => { result??; }
    }
    if mode.starts_with("timeout") {
        assert!(
            tokio::time::timeout(Duration::from_millis(50), &mut future)
                .await
                .is_err()
        );
    }
    drop(future);
    // Explicit discard: never return the uncertain connection to a pool.
    drop(connection);
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect(url)
        .await?;
    let replacement: i32 = sqlx::query("SELECT pg_backend_pid()")
        .fetch_one(&pool)
        .await?
        .get(0);
    assert_ne!(pid, replacement);
    pool.close().await;
    println!("{{\"abandoned_pid\":{pid},\"checkout_pid\":{replacement},\"phase\":\"discarded\"}}");
    Ok(())
}
