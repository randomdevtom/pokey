//! Live check of the updater, run from a copy in a scratch folder:
//! `update_check <version>` replaces this very binary with Pokey <version>
//! from the GitHub release (download, checksum, swap). Release builds only.

fn main() -> anyhow::Result<()> {
    let version = std::env::args()
        .nth(1)
        .expect("usage: update_check <version>");
    println!("latest release: {}", pokey::update::latest()?);
    println!("replacing {}", pokey::update::target()?.display());
    pokey::update::install(&version)?;
    println!("installed Pokey {version}");
    Ok(())
}
