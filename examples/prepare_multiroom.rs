//! Apply the timing-only adapter to a private copy of the exact crate selected
//! by Cargo. Leave both the Cargo registry and the normal application build alone.
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{env, fs, path::PathBuf, process::Command};

fn main() -> Result<()> {
    let home = env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| env::home_dir().map(|dir| dir.join(".cargo")))
        .context("No Cargo home")?;
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let name = "shairplay-0.13.0";
    let digest = "074c91db1c315a030271917555afa5546380abee70e2b36b382b7cc70da9971b";
    let archive = fs::read_dir(home.join("registry/cache"))?
        .flatten()
        .map(|d| d.path().join(format!("{name}.crate")))
        .find(|p| fs::read(p).is_ok_and(|data| format!("{:x}", Sha256::digest(data)) == digest))
        .context("Missing verified shairplay 0.13.0 archive. Run cargo fetch --locked.")?;
    let runtime = root.join(".runtime");
    fs::create_dir_all(&runtime)?;
    let dest = runtime.join(name);
    let patch = root.join("multiroom.patch");
    let id = format!("{:x}", Sha256::digest(fs::read(&patch)?));
    if fs::read_to_string(dest.join(".adapter")).ok().as_ref() == Some(&id) {
        return Ok(());
    }
    let temp = runtime.join(format!("prepare-{name}-{}", std::process::id()));
    fs::create_dir(&temp)?;
    ensure!(
        Command::new("tar")
            .arg("-xf")
            .arg(archive)
            .current_dir(&temp)
            .status()?
            .success(),
        "Unpack failed"
    );
    let source = temp.join(name);
    ensure!(
        Command::new("git")
            .args(["apply", "--whitespace=nowarn"])
            .arg(patch)
            .current_dir(&source)
            .env("GIT_CEILING_DIRECTORIES", &temp)
            .status()?
            .success(),
        "Could not apply timing patch"
    );
    fs::write(source.join(".adapter"), id)?;
    if dest.exists() {
        ensure!(
            dest.join(".adapter").is_file() && !dest.is_symlink(),
            "Refusing to replace an unmanaged directory"
        );
        fs::rename(&dest, temp.join("old"))?;
    }
    fs::rename(source, &dest)?;
    fs::remove_dir_all(temp)?;
    Ok(())
}
