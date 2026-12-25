//! A stable number for each dimension of a world, for `OwnerKey`.
use super::{Error, VolumeStore, ownership::checksum};
use cap_fs_ext::{FollowSymlinks, OpenOptionsFollowExt};
use cap_std::fs::OpenOptions;
use std::io::{self, Read};

const FILE: &str = "dimensions-v1";
/// Always numbered 0, 1 and 2, and not in the file.
const VANILLA: [&str; 3] = [
    "minecraft:overworld",
    "minecraft:the_nether",
    "minecraft:the_end",
];
const MAX_DIMENSIONS: usize = 4096;
const MAX_NAME: usize = 256;
const MAX_BYTES: usize = 64 + MAX_DIMENSIONS * (MAX_NAME + 1);

fn invalid() -> Error {
    let why = "invalid list of dimensions";
    Error::Io(io::Error::new(io::ErrorKind::InvalidData, why))
}
fn valid(name: &str) -> bool {
    name.len() <= MAX_NAME && name.contains(':') && name.bytes().all(|b| b.is_ascii_graphic())
}
/// A checksum, then a name per line.
fn encode(names: &[String]) -> Vec<u8> {
    let list: String = names.iter().map(|n| format!("{n}\n")).collect();
    format!("{:016x}\n{list}", checksum(list.as_bytes())).into_bytes()
}
fn decode(bytes: &[u8]) -> Result<Vec<String>, Error> {
    let text = std::str::from_utf8(bytes).map_err(|_| invalid())?;
    let (sum, list) = text.split_once('\n').ok_or_else(invalid)?;
    let names: Vec<String> = list.lines().map(str::to_owned).collect();
    let sound = sum == format!("{:016x}", checksum(list.as_bytes()))
        && names.len() <= MAX_DIMENSIONS - VANILLA.len()
        && names.iter().enumerate().all(|(n, name)| {
            valid(name) && !VANILLA.contains(&name.as_str()) && !names[..n].contains(name)
        });
    if sound { Ok(names) } else { Err(invalid()) }
}

impl VolumeStore {
    /// The world's dimensions; the place in the list is the number. An error if the ledger knows
    /// of more: then the list is lost, and its numbers must not be given to others.
    pub fn dimensions(&self) -> Result<Vec<String>, Error> {
        let _g = self.lock()?;
        self.read_dimensions()
    }
    /// The number of a dimension, giving it one if it has none.
    pub fn number_dimension(&self, name: &str) -> Result<u32, Error> {
        let _g = self.lock()?;
        let mut names = self.read_dimensions()?;
        if let Some(number) = names.iter().position(|n| n == name) {
            // It may be there from a commit that could not be synced.
            self.sync_dir()?;
            return Ok(number as u32);
        }
        if !valid(name) {
            return Err(invalid());
        }
        if names.len() >= MAX_DIMENSIONS {
            return Err(Error::Full);
        }
        names.push(name.to_owned());
        self.replace(FILE, &encode(&names[VANILLA.len()..]))?;
        Ok(names.len() as u32 - 1)
    }
    fn read_dimensions(&self) -> Result<Vec<String>, Error> {
        let mut options = OpenOptions::new();
        options.read(true).follow(FollowSymlinks::No);
        let others = match self.dir.open_with(FILE, &options) {
            Ok(file) if !file.metadata()?.is_file() => return Err(invalid()),
            Ok(file) => {
                let mut bytes = Vec::new();
                file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
                decode(&bytes)?
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e.into()),
        };
        let mut names: Vec<String> = VANILLA.map(str::to_owned).into();
        names.extend(others);
        let known = |number: u32| (number as usize) < names.len();
        if !self.placed_dimensions()?.into_iter().all(known) {
            return Err(invalid());
        }
        Ok(names)
    }
}

#[cfg(test)]
mod tests {
    use super::super::ownership::OwnerKey;
    use super::*;
    use cap_std::{ambient_authority, fs::Dir};

    fn store(path: &std::path::Path) -> VolumeStore {
        let store =
            VolumeStore::open(&Dir::open_ambient_dir(path, ambient_authority()).unwrap()).unwrap();
        store.ensure_ownership().unwrap();
        store
    }

    #[test]
    fn numbers_stay() {
        let dir = tempfile::tempdir().unwrap();
        let s = store(dir.path());
        assert_eq!(s.dimensions().unwrap(), VANILLA);
        assert_eq!(s.number_dimension("minecraft:the_end").unwrap(), 2);
        assert!(!dir.path().join("finality-volumes").join(FILE).exists());
        assert_eq!(s.number_dimension("example:moon").unwrap(), 3);
        assert_eq!(s.number_dimension("example:mars").unwrap(), 4);
        drop(s);
        let s = store(dir.path());
        assert_eq!(s.number_dimension("example:moon").unwrap(), 3);
        assert_eq!(
            s.dimensions().unwrap()[3..],
            ["example:moon", "example:mars"]
        );
        for bad in ["", "moon", "a:b\nc:d", "a: b"] {
            assert!(s.number_dimension(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_lost_or_damaged_list_is_not_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let s = store(dir.path());
        let file = dir.path().join("finality-volumes").join(FILE);
        let moon = s.number_dimension("example:moon").unwrap();
        let at = OwnerKey::from_server_location(moon, 1, 2, 3);
        s.take_place(at, None).unwrap();
        let good = std::fs::read(&file).unwrap();
        let mut bad = good.clone();
        *bad.last_mut().unwrap() ^= 1;
        std::fs::write(&file, &bad).unwrap();
        assert!(s.dimensions().is_err());
        std::fs::remove_file(&file).unwrap();
        assert!(s.dimensions().is_err());
        assert!(s.number_dimension("example:mars").is_err());
        assert!(!file.exists());
        std::fs::write(&file, &good).unwrap();
        assert_eq!(s.number_dimension("example:mars").unwrap(), 4);
    }
}
