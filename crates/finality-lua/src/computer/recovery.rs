//! `/recover`: operators list the world's lost disks, get them back as computer items, or delete them.
use super::{World, carry, in_use, is_computer, kinds, release, world};
use finality_vfs::volume::{VolumeId, ownership::OwnerKey};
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
/// Stands for all empty ones where an ID is expected. No ID begins like that.
const EMPTY: &str = "empty";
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
    let usages = [
        "recover [id:word]",
        "recover list [page:integer]",
        "recover delete <id:word>",
        "recover delete <id:word> confirm",
    ];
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
        ["recover"] | ["recover", "delete"] | ["recover", "delete", "confirm"] => known(&["id"]),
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
        Some(CommandArgumentValue::String(id)) if words.contains(&"delete") => {
            delete(host, id, words.contains(&"confirm"))
        }
        Some(CommandArgumentValue::String(id)) => give(host, command.player(), id),
        _ => {
            let page = match command.argument("page") {
                Some(CommandArgumentValue::Integer(page)) => usize::try_from(*page).unwrap_or(1),
                _ => 1,
            };
            survey(host).and_then(|disks| with_world(|w| Ok(list(w, &disks, page))))
        }
    };
    let _ = match result {
        Ok(text) => host.commands().feedback(Text::literal(text)),
        Err(text) => host.commands().failure(Text::literal(text)),
    };
    true
}
fn with_world<T>(act: impl FnOnce(&mut World) -> Result<T, String>) -> Result<T, String> {
    act(world().as_mut().ok_or("computer storage unavailable")?)
}

/// Look for the computers of all disks. Loads no chunks.
fn survey(host: &dyn ServerHost) -> Result<Vec<(VolumeId, Place)>, String> {
    let (owners, dimensions) = with_world(|w| {
        let owners = w.store.owners().map_err(|e| e.to_string())?;
        Ok((owners, w.dimensions.clone()))
    })?;
    let block_at = |at: OwnerKey| {
        let (dimension, pos) = at.server_location();
        let level = host.level(dimensions.get(dimension as usize)?)?;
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

fn list(world: &World, disks: &[(VolumeId, Place)], page: usize) -> String {
    let mut lost = Vec::new();
    for &(id, place) in disks {
        match world.store.glance(id) {
            _ if matches!(place, Place::InUse(_)) => {}
            Ok((_, false)) => {}
            Ok((saved, true)) => lost.push((id, place, Some(saved))),
            Err(_) => lost.push((id, place, None)),
        }
    }
    let empty = empty_ones(world, disks).count();
    let mut note = String::new();
    if empty > 0 {
        note = format!("\n{empty} empty, not listed: /recover delete {EMPTY}");
    }
    if lost.is_empty() {
        return "No lost disks".to_owned() + &note;
    }
    lost.sort_by_key(|(.., saved)| Reverse(*saved));
    let pages = lost.len().div_ceil(PAGE);
    let page = page.clamp(1, pages);
    let mut text = format!("Lost disks: {} (page {page} of {pages})", lost.len());
    for &(id, place, saved) in lost.iter().skip((page - 1) * PAGE).take(PAGE) {
        text += "\n";
        text += &describe(world, id, place, saved);
    }
    text + "\nGet one with /recover <id>, or delete it with /recover delete <id>" + &note
}
/// Disks without a computer that hold nothing. Those of places that are not loaded may be in use.
fn empty_ones<'a>(world: &'a World, disks: &'a [(VolumeId, Place)]) -> impl Iterator<Item = (VolumeId, Option<OwnerKey>)> + 'a {
    // Read once: a world may have thousands of disks.
    let locked = world.store.locked().ok();
    disks.iter().filter_map(move |&(id, place)| {
        let at = match place {
            Place::InUse(_) | Place::Unloaded(_) => return None,
            Place::Vanished(at) => Some(at),
            Place::Item => None,
        };
        let kept = locked.as_ref().is_none_or(|locked| locked.contains(&id));
        (!kept && world.store.glance(id).is_ok_and(|(_, holds)| !holds)).then_some((id, at))
    })
}
/// Delete all of them.
fn delete_empty(world: &mut World, disks: &[(VolumeId, Place)], confirm: bool) -> Result<String, String> {
    let empty: Vec<_> = empty_ones(world, disks).collect();
    let count = empty.len();
    if count == 0 {
        return Err("No empty disks without a computer".into());
    }
    if !confirm {
        return Ok(format!(
            "{count} empty without a computer. An item that carries one will start with a new one.\n\
             To delete them for good: /recover delete {EMPTY} confirm"
        ));
    }
    for (id, _) in &empty {
        world.power_off(*id);
    }
    world.store.delete_all(&empty).map_err(|e| e.to_string())?;
    log::info!("[computer] deleted {count} empty disks");
    Ok(format!("Deleted {count} empty"))
}
fn describe(world: &World, id: VolumeId, place: Place, saved: Option<SystemTime>) -> String {
    let short = short(id);
    let disk = match world.store.load(id) {
        Ok(disk) => disk,
        Err(e) => return format!("{short}: cannot be read: {e}"),
    };
    let files = disk.usage().0;
    let s = if files == 1 { "" } else { "s" };
    let age = saved.map_or("?".into(), |t| ago(t.elapsed().unwrap_or_default()));
    let place = match place {
        Place::InUse(at) => format!("in use at {}", world.spot(at)),
        Place::Vanished(at) => format!("computer gone from {}", world.spot(at)),
        Place::Unloaded(at) => format!("chunk not loaded: {}", world.spot(at)),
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
impl World {
    fn dimension(&self, at: OwnerKey) -> &str {
        let name = self.dimensions.get(at.server_location().0 as usize);
        name.map_or("?", String::as_str)
    }
    fn spot(&self, at: OwnerKey) -> String {
        let (_, [x, y, z]) = at.server_location();
        let name = self.dimension(at).trim_start_matches("minecraft:");
        format!("{x} {y} {z} in {name}")
    }
}
fn in_use_at(at: OwnerKey) -> String {
    let spot = with_world(|w| Ok(w.spot(at)));
    format!("That disk is in use at {}", spot.unwrap_or_default())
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
        Place::InUse(at) => return Err(in_use_at(at)),
        Place::Vanished(at) => {
            let (_, pos) = at.server_location();
            let dimension = with_world(|w| Ok(w.dimension(at).to_owned()))?;
            let stack =
                release(&dimension, pos, item).ok_or("The disk cannot be released: see the log")?;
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
/// Delete a lost disk for good. Without `confirm` it only says what would go.
fn delete(host: &dyn ServerHost, name: &str, confirm: bool) -> Result<String, String> {
    if name == EMPTY {
        let disks = survey(host)?;
        return with_world(|w| delete_empty(w, &disks, confirm));
    }
    let (id, place) = find(&survey(host)?, name)?;
    let at = match place {
        Place::InUse(at) => return Err(in_use_at(at)),
        Place::Unloaded(at) => {
            let spot = with_world(|w| Ok(w.spot(at)))?;
            return Err(format!(
                "Its computer may still stand at {spot}: go there first, so that the place is loaded"
            ));
        }
        Place::Vanished(at) => Some(at),
        Place::Item => None,
    };
    let done = with_world(|w| {
        if !confirm {
            let saved = w.store.glance(id).ok().map(|(saved, _)| saved);
            let what = describe(w, id, place, saved);
            let item = match place {
                Place::Item => "\nIf an item with it still exists, that item starts with an empty one.",
                _ => "",
            };
            let short = short(id);
            return Ok(format!(
                "{what}{item}\nTo delete it for good: /recover delete {short} confirm"
            ));
        }
        // It may still run where its block vanished.
        w.power_off(id);
        w.store.delete(id, at).map_err(|e| e.to_string())?;
        Ok(format!("Deleted disk {}", short(id)))
    })?;
    if confirm {
        log::info!("[computer] deleted disk {id}");
    }
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::super::tests::{new_world, overworld};
    use super::*;
    use finality_vfs::Filesystem;

    #[test]
    fn lost_disks_are_listed() {
        let tmp = tempfile::tempdir().unwrap();
        let world = new_world(tmp.path());
        let store = world.store.clone();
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
        let first = list(&world, &disks, 1);
        assert!(
            first.starts_with("Lost disks: 10 (page 1 of 2)\n"),
            "{first}"
        );
        // The header, the disks, what to do, and a note on the empty one.
        assert_eq!(first.lines().count(), PAGE + 3);
        assert!(first.ends_with("\n1 empty, not listed: /recover delete empty"), "{first}");
        let all = first + &list(&world, &disks, 99);
        let want = "1 file, just now, computer gone from 2 0 0 in overworld: note2\n";
        assert!(all.contains(want), "{all}");
        assert!(
            !all.contains("note1\n") && !all.contains(" 0 0 0 "),
            "{all}"
        );
        assert_eq!(list(&world, &disks[1..2], 1), "No lost disks");
        assert_eq!(find(&disks, &short(disks[3].0)), Ok(disks[3]));
        assert!(find(&disks, "").is_err() && find(&disks, "xyz").is_err());

        let mut world = world;
        let known = world.store.owners().unwrap().len();
        assert!(delete_empty(&mut world, &disks, false).unwrap().starts_with("1 empty"));
        assert_eq!(world.store.owners().unwrap().len(), known);
        assert_eq!(delete_empty(&mut world, &disks, true), Ok("Deleted 1 empty".into()));
        assert_eq!(world.store.owners().unwrap().len(), known - 1);
        assert!(delete_empty(&mut world, &disks[1..], true).is_err());
    }

    #[test]
    fn locked_empty_disks_stay() {
        let tmp = tempfile::tempdir().unwrap();
        let mut world = new_world(tmp.path());
        let mut disks = Vec::new();
        for x in 0..3 {
            let at = overworld([x, 0, 0]);
            let (id, owner, _) = world.store.take_place_by(Some(1), at, None).unwrap();
            world.store.set_locked(id, owner, x == 1).unwrap();
            disks.push((id, Place::Vanished(at)));
        }
        assert_eq!(delete_empty(&mut world, &disks, true), Ok("Deleted 2 empty".into()));
        let left: Vec<_> = world.store.owners().unwrap().iter().map(|(id, _)| *id).collect();
        assert_eq!(left, [disks[1].0]);
    }
}
