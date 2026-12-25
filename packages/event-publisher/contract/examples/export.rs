//! Run from packages/event-publisher with cargo run -p event-contract --example export.
fn main() -> std::io::Result<()> {
    for topic in event_contract::ALL {
        std::fs::write(
            format!("schemas/{}.json", topic.name()),
            format!("{}\n", serde_json::to_string_pretty(&topic.schema())?),
        )?;
    }
    std::fs::write(
        format!("schemas/{}.json", event_contract::release::TOPIC),
        format!(
            "{}\n",
            serde_json::to_string_pretty(&event_contract::release::ReleaseHint::schema())?
        ),
    )?;
    Ok(())
}
