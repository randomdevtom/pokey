//! Checks a party's short code on the real pairing server (`invite_check`):
//! the host hands it out, and three people redeem it one after another.

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let code = format!("{}-otter-mango", 1000 + std::process::id() % 9000);
    let host = tokio::spawn(pokey::pairing::host_party_code(
        code.clone(),
        "the-long-party-code".into(),
    ));
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    for who in 0..3 {
        let got = pokey::pairing::redeem(&code.to_uppercase()).await?;
        println!("joiner {who}: {got}");
    }
    host.abort();
    match pokey::pairing::redeem(&code).await {
        Ok(got) => println!("after the host left: {got} (wrong!)"),
        Err(e) => println!("after the host left: {e:#}"),
    }
    Ok(())
}
