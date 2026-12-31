#[derive(Debug, clap::Args)]
pub struct SetupArgs {}
#[derive(Debug, clap::Args)]
pub struct PeopleArgs {}
pub fn setup(_: SetupArgs) -> anyhow::Result<()> {
    Ok(())
}
pub fn people(_: PeopleArgs) -> anyhow::Result<()> {
    Ok(())
}
