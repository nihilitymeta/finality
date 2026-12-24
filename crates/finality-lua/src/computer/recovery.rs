//! `/recover`: operators list the world's lost disks and get them back as computer items.
use super::{DIMENSIONS, World, carry, in_use, is_computer, kinds, release, world};
use finality_vfs::volume::{VolumeId, VolumeStore, ownership::OwnerKey};
use mod_api::{
    Command, CommandArgumentValue, CommandInvocation, ItemStack, PlayerRef, ServerHost, Text,
};
use std::cmp::Reverse;
use std::time::{Duration, SystemTime};

/// Permission level: it reaches everybody's disks.
const LEVEL: u8 = 4;
/// Disks listed at once.
const PAGE: usize = 8;
/// How much of a disk's name is shown. The start of a name is enough to pick it.
const SHOWN: usize = 12;
/// Characters of file names shown for each.
const NAMES: usize = 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    /// Its computer stands where the ledger says.
    InUse(OwnerKey),
    /// Something else is there.
    Vanished(OwnerKey),
    /// That part of the world is not loaded.
    Unloaded(OwnerKey),
    /// An item carries it, if that still exists.
    Item,
}

pub(crate) fn commands() -> impl Iterator<Item = Command> {
    let usages = ["recover [id:word]", "recover list [page:integer]"];
    let usages = usages.into_iter().filter(|_| in_use());
    usages.map(|usage| Command::op(usage, LEVEL))
}
/// False if the command is not ours. Other mods may have a `/recover` too, and the lowest level of
/// commands with the same words decides who may run them, so the level is checked again.
pub(crate) fn run(host: &mut dyn ServerHost, command: &CommandInvocation) -> bool {
    let words: Vec<&str> = command.literals.iter().map(String::as_str).collect();
    let known = |names: &[&str]| {
        command
            .arguments
            .iter()
            .all(|a| names.contains(&a.name.as_str()))
    };
    let ours = match words[..] {
        ["recover"] => known(&["id"]),
        ["recover", "list"] => known(&["page"]),
        _ => false,
    };
    if !ours || !in_use() {
        return false;
    }
    let who = host.players().acting_player();
    if who.is_some_and(|p| p.permission_level(host).unwrap_or(0) < LEVEL) {
        let _ = host.commands().failure(Text::literal("Only for operators"));
        return true;
    }
    let result = match command.argument("id") {
        Some(CommandArgumentValue::String(id)) => give(host, command.player(), id),
        _ => {
            let page = match command.argument("page") {
                Some(CommandArgumentValue::Integer(page)) => usize::try_from(*page).unwrap_or(1),
                _ => 1,
            };
            survey(host).and_then(|disks| with_world(|w| Ok(list(&w.store, &disks, page))))
        }
    };
    let _ = match result {
        Ok(text) => host.commands().feedback(Text::literal(text)),
        Err(text) => host.commands().failure(Text::literal(text)),
    };
    true
}
fn with_world<T>(act: impl FnOnce(&World) -> Result<T, String>) -> Result<T, String> {
    act(world().as_ref().ok_or("computer storage unavailable")?)
}

/// Look for the computers of all disks. Loads no chunks.
fn survey(host: &dyn ServerHost) -> Result<Vec<(VolumeId, Place)>, String> {
    let owners = with_world(|w| w.store.owners().map_err(|e| e.to_string()))?;
    let block_at = |at: OwnerKey| {
        let (dimension, pos) = at.server_location();
        let level = host.level(DIMENSIONS.get(dimension as usize)?)?;
        level.block(host, pos)
    };
    let place = |at: Option<OwnerKey>| match at.map(|at| (at, block_at(at))) {
        None => Place::Item,
        Some((at, None)) => Place::Unloaded(at),
        Some((at, Some(block))) if is_computer(block) => Place::InUse(at),
        Some((at, Some(_))) => Place::Vanished(at),
    };
    Ok(owners.into_iter().map(|(id, at)| (id, place(at))).collect())
}

fn list(store: &VolumeStore, disks: &[(VolumeId, Place)], page: usize) -> String {
    let mut lost = Vec::new();
    for &(id, place) in disks {
        match store.glance(id) {
            _ if matches!(place, Place::InUse(_)) => {}
            Ok((_, false)) => {}
            Ok((saved, true)) => lost.push((id, place, Some(saved))),
            Err(_) => lost.push((id, place, None)),
        }
    }
    if lost.is_empty() {
        return "No lost disks".into();
    }
    lost.sort_by_key(|(.., saved)| Reverse(*saved));
    let pages = lost.len().div_ceil(PAGE);
    let page = page.clamp(1, pages);
    let mut text = format!("Lost disks: {} (page {page} of {pages})", lost.len());
    for &(id, place, saved) in lost.iter().skip((page - 1) * PAGE).take(PAGE) {
        text += "\n";
        text += &describe(store, id, place, saved);
    }
    text + "\nGet one with /recover <id>"
}
fn describe(store: &VolumeStore, id: VolumeId, place: Place, saved: Option<SystemTime>) -> String {
    let short = short(id);
    let disk = match store.load(id) {
        Ok(disk) => disk,
        Err(e) => return format!("{short}: cannot be read: {e}"),
    };
    let files = disk.usage().0;
    let s = if files == 1 { "" } else { "s" };
    let age = saved.map_or("?".into(), |t| ago(t.elapsed().unwrap_or_default()));
    let place = match place {
        Place::InUse(at) => format!("in use at {}", spot(at)),
        Place::Vanished(at) => format!("computer gone from {}", spot(at)),
        Place::Unloaded(at) => format!("chunk not loaded: {}", spot(at)),
        Place::Item => "no computer, perhaps in an item".into(),
    };
    // The names at the top tell the disks apart.
    let mut names = disk.list("/").unwrap_or_default().join(" ");
    if names.chars().count() > NAMES {
        names = names.chars().take(NAMES).chain("...".chars()).collect();
    }
    format!("{short}: {files} file{s}, {age}, {place}: {names}")
}
fn short(id: VolumeId) -> String {
    id.to_string()[..SHOWN].into()
}
fn spot(at: OwnerKey) -> String {
    let (dimension, [x, y, z]) = at.server_location();
    let name = DIMENSIONS.get(dimension as usize).unwrap_or(&"?");
    format!("{x} {y} {z} in {}", name.trim_start_matches("minecraft:"))
}
fn ago(time: Duration) -> String {
    let minutes = time.as_secs() / 60;
    match minutes {
        0 => "just now".into(),
        1..60 => format!("{minutes} min ago"),
        60..2880 => format!("{} h ago", minutes / 60),
        _ => format!("{} days ago", minutes / 1440),
    }
}

fn find(disks: &[(VolumeId, Place)], name: &str) -> Result<(VolumeId, Place), String> {
    let mut found = disks
        .iter()
        .filter(|(id, _)| id.to_string().starts_with(name));
    match (found.next(), found.next()) {
        (Some(disk), None) => Ok(*disk),
        (None, _) => Err(format!("No disk {name}")),
        _ => Err("Several disks begin like that: type more of the ID".into()),
    }
}
/// Hand a disk to a player. One whose computer is certainly gone is moved. Of any other a copy is
/// made, because its item or its computer may still exist.
fn give(
    host: &mut dyn ServerHost,
    player: Option<PlayerRef>,
    name: &str,
) -> Result<String, String> {
    let player = player.ok_or("Only a player can get a disk: use /execute as")?;
    let (id, place) = find(&survey(host)?, name)?;
    // Nobody recorded which kind of computer it was; a disk works in any.
    let item = kinds().first().ok_or("no computer item")?.item;
    let (stack, given) = match place {
        Place::InUse(at) => return Err(format!("That disk is in use at {}", spot(at))),
        Place::Vanished(at) => {
            let (dimension, pos) = at.server_location();
            let dimension = DIMENSIONS.get(dimension as usize).ok_or("no such place")?;
            let stack =
                release(dimension, pos, item).ok_or("The disk cannot be released: see the log")?;
            (stack, format!("Recovered disk {}", short(id)))
        }
        Place::Unloaded(_) | Place::Item => {
            let copy = with_world(|w| w.store.copy_detached(id).map_err(|e| e.to_string()));
            let (copy, ticket) = copy?;
            let mut stack = ItemStack::of(item);
            let data = stack.apply_components(&carry(copy, ticket));
            data.map_err(|e| format!("The item cannot be made: {e}"))?;
            let given = format!(
                "Recovered a copy of disk {} as {}. The original stays: its computer may still exist",
                short(id),
                short(copy)
            );
            (stack, given)
        }
    };
    log::info!("[computer] {given}");
    // If this fails the disk is in the list as one without a computer.
    let done = player.give_stack(host, stack);
    done.map_err(|e| format!("The item cannot be given, try again: {e:?}"))?;
    Ok(given)
}

#[cfg(test)]
mod tests {
    use super::super::tests::{new_world, overworld};
    use super::*;
    use finality_vfs::Filesystem;

    #[test]
    fn lost_disks_are_listed() {
        let tmp = tempfile::tempdir().unwrap();
        let store = new_world(tmp.path()).store;
        let mut disks = Vec::new();
        for x in 0..12 {
            let at = overworld([x, 0, 0]);
            let (id, owner, _) = store.take_place(at, None).unwrap();
            let mut disk = Filesystem::new();
            disk.write(&format!("/note{x}"), b"hi").unwrap();
            // The first one stays empty.
            if x > 0 {
                let saved = store.save_owned(id, owner, &Filesystem::new(), &disk);
                saved.unwrap();
            }
            let place = [Place::Vanished, Place::InUse][usize::from(x == 1)];
            disks.push((id, place(at)));
        }
        let first = list(&store, &disks, 1);
        assert!(
            first.starts_with("Lost disks: 10 (page 1 of 2)\n"),
            "{first}"
        );
        assert_eq!(first.lines().count(), PAGE + 2);
        let all = first + &list(&store, &disks, 99);
        let want = "1 file, just now, computer gone from 2 0 0 in overworld: note2\n";
        assert!(all.contains(want), "{all}");
        assert!(
            !all.contains("note1\n") && !all.contains(" 0 0 0 "),
            "{all}"
        );
        assert_eq!(list(&store, &disks[..2], 1), "No lost disks");
        assert_eq!(find(&disks, &short(disks[3].0)), Ok(disks[3]));
        assert!(find(&disks, "").is_err() && find(&disks, "xyz").is_err());
    }
}
