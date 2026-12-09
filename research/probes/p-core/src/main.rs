use clap::Parser;

#[derive(Parser, Debug)]
struct Args {
    #[arg(default_value = "hi")]
    prompt: String,
}

#[derive(serde::Serialize)]
struct Ev {
    ev: String,
    turn: u32,
}

#[derive(thiserror::Error, Debug)]
enum E {
    #[error("io failure")]
    Io(#[from] std::io::Error),
}

fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let _cfg: toml::Value = toml::from_str("a = 1\n")?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let n: u32 = rt.block_on(async {
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        7
    });
    let ev = Ev {
        ev: "turn_end".into(),
        turn: n,
    };
    let io_probe = matches!(E::Io(std::io::Error::other("x")), E::Io(_));
    println!("{} {} {}", args.prompt, serde_json::to_string(&ev)?, io_probe);
    Ok(())
}
