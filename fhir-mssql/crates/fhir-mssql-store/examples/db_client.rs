//! Local database helper for `scripts/db.sh`. A SQL argument runs one batch.
//! With no argument, read one statement per line on the same connection.

use std::io::{self, BufRead, Write};

use mssql_driver::{Client, Config};
use tokio::net::TcpStream;
use tokio_util::compat::TokioAsyncWriteCompatExt;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = Config::from_ado_string(&std::env::var("MSSQL_PROBE_DSN")?)?;
    let tcp = TcpStream::connect(config.get_addr()).await?;
    tcp.set_nodelay(true)?;
    let mut client = Client::connect(config, tcp.compat_write()).await?;

    if let Some(sql) = std::env::args().nth(1) {
        client.simple_query(sql).await?.into_results().await?;
        return Ok(());
    }

    let mut lines = io::stdin().lock().lines();
    loop {
        print!("1> ");
        io::stdout().flush()?;
        let Some(line) = lines.next().transpose()? else {
            println!();
            break;
        };
        if line.trim().is_empty() {
            continue;
        }
        let result = async { client.simple_query(line).await?.into_results().await }.await;
        match result {
            Ok(results) => {
                for row in results.into_iter().flatten() {
                    let cells: Vec<_> = row.cells().map(|(_, data)| format!("{data:?}")).collect();
                    println!("{}", cells.join(" | "));
                }
            }
            Err(e) => eprintln!("error: {e}"),
        }
    }
    Ok(())
}
