use agent_client_protocol::{Error, Stdio};

fn touch(_r: Option<Stdio>) {}

fn main() {
    let _err = Error::new(-32602, "bad request");
    touch(None);
    println!("acp types ready");
}
