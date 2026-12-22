//! Offline developer provisioning: never accepts game/player input.
use cap_std::{ambient_authority, fs::Dir};
use finality_vfs::{Filesystem, volume::VolumeStore};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let world = args
        .next()
        .ok_or("usage: provision_dev_computer WORLD_DIRECTORY")?;
    if args.next().is_some() {
        return Err("usage: provision_dev_computer WORLD_DIRECTORY".into());
    }
    let dir = Dir::open_ambient_dir(world, ambient_authority())?;
    let store = VolumeStore::open(&dir)?;
    let id = store.create()?;
    let empty = store.load(id)?;
    let mut data = Filesystem::new();
    data.write("/hello.txt", b"Finality fixture\n")
        .map_err(|e| format!("{e:?}"))?;
    store.save(id, &empty, &data)?;
    println!("{id}");
    Ok(())
}
