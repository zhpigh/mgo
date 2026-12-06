use mgo_conformance::Harness;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let report = Harness::default().run_suite()?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}
