fn main() {
    let agent: ureq::Agent = ureq::Agent::new_with_config(ureq::Agent::config_builder().build());
    if std::env::var("RUN").is_ok() {
        let mut res = agent
            .post("https://example.invalid/v1/chat/completions")
            .send_json(serde_json::json!({"model": "probe"}))
            .unwrap();
        println!("{}", res.body_mut().read_to_string().unwrap());
    } else {
        println!("ureq agent ready");
    }
}
