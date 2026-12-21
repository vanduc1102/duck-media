mod fixtures;
mod utils;

use fixtures::{server, Error, TestServer};
use rstest::rstest;

#[rstest]
fn index_json_version(server: TestServer) -> Result<(), Error> {
    let resp = reqwest::blocking::get(format!("{}?json", server.url()))?;
    let json: serde_json::Value = serde_json::from_str(&resp.text()?)?;
    assert_eq!(json["version"], env!("CARGO_PKG_VERSION"));
    Ok(())
}

#[rstest]
fn html_includes_version(server: TestServer) -> Result<(), Error> {
    let resp = reqwest::blocking::get(server.url())?;
    let text = resp.text()?;
    let json = utils::retrieve_json(&text).ok_or("missing index data")?;
    assert_eq!(json["version"], env!("CARGO_PKG_VERSION"));
    assert!(text.contains(r#"id="appVersion""#));
    Ok(())
}

#[rstest]
fn noscript_includes_version(server: TestServer) -> Result<(), Error> {
    let resp = reqwest::blocking::get(format!("{}?noscript", server.url()))?;
    let text = resp.text()?;
    assert!(text.contains(&format!(
        "<footer>duck-media v{}</footer>",
        env!("CARGO_PKG_VERSION")
    )));
    Ok(())
}
