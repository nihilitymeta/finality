//! A dropped item that a mod removed stays in its list until the level's next sweep of removals.
//! Until then nothing may take it. One test for each place that takes dropped items, each with the
//! same take of an item that nobody removed.
use super::{BlockEntity, Game};
use crate::game::native_entity_refs::tests::{prepare_entity_ticking_neighborhood, with_game};
use crate::game::native_guest_turn_tests::with_guests;
use horizon_client::items::ItemStack;
use horizon_core::position::ChunkPos;
use mod_api::{Hooks, HostSide, ModEntry, RemovalReason, ServerHost};
use std::sync::{Arc, Mutex};

const EMERALD: &str = "minecraft:emerald";
const HOPPER: (i32, i32, i32) = (5, 100, 8);

/// Discards one item entity, the next time the hook of that name runs.
#[derive(Clone, Default)]
struct Remover(Arc<Mutex<Option<(&'static str, u32)>>>);

impl Remover {
    fn arm(&self, hook: &'static str, item: u32) {
        *self.0.lock().unwrap() = Some((hook, item));
    }
    fn fired(&self) -> bool {
        self.0.lock().unwrap().is_none()
    }
    fn heard(&self, host: &mut dyn ServerHost, hook: &str) {
        let mut armed = self.0.lock().unwrap();
        if armed.is_some_and(|(at, _)| at == hook) {
            let (_, item) = armed.take().unwrap();
            drop(armed);
            let item = host.entity(item).unwrap();
            assert!(item.discard(host));
        }
    }
}

#[mod_api::__subscriptions]
impl Hooks for Remover {
    fn entity_tick_listened(
        &self,
        _: &mut dyn ServerHost,
        event: &mut mod_api::EntityTickListenedEvent,
    ) {
        event.listened = true;
    }
    fn entity_tick_pre(
        &self,
        host: &mut dyn ServerHost,
        event: &mut mod_api::EntityTickPreEvent<'_>,
    ) -> mod_api::Flow {
        if event.kind != "minecraft:item" {
            self.heard(host, "entity_tick_pre");
        }
        mod_api::Flow::Continue
    }
    fn player_tick_pre(&self, host: HostSide<'_>, _: &mut mod_api::PlayerTickPreEvent) {
        if let HostSide::Server(host) = host {
            self.heard(host, "player_tick_pre");
        }
    }
    fn item_picked_up(&self, host: &mut dyn ServerHost, _: &mut mod_api::ItemPickedUpEvent<'_>) {
        self.heard(host, "item_picked_up");
    }
    fn prepare_hopper_transfer(
        &self,
        host: &mut dyn ServerHost,
        _: &mut mod_api::PrepareHopperTransferEvent,
    ) {
        self.heard(host, "prepare_hopper_transfer");
    }
}

fn with_remover(test: impl FnOnce(&Remover)) {
    let remover = Remover::default();
    let mods = vec![ModEntry::new("remover", Box::new(remover.clone()))].into();
    mod_platform::testing::with_mods(mods, || test(&remover));
}

fn run(game: &mut Game<'_>, command: &str) {
    assert!(game.run_command(command), "{command}");
}

/// A level whose chunk at the origin ticks, with a floor to stand on.
fn level(game: &mut Game<'_>) {
    game.options.dedicated = Some(Vec::new());
    game.player = None;
    game.world_root = game.save.root.clone();
    game.build_registries();
    game.set_allow_commands(true);
    prepare_entity_ticking_neighborhood(game, ChunkPos::new(0, 0));
    run(game, "forceload add 0 0 15 15");
    run(game, "gamerule spawn_mobs false");
    run(game, "fill 0 99 0 15 99 15 minecraft:stone");
    game.update_chunk_tickets();
    assert!(game.entity_ticking_area()(2, 8));
}

fn drop_item(game: &mut Game<'_>, item: &str, at: [f64; 3]) -> u32 {
    game.spawn_item(ItemStack::new(item, 1), at, [0.0; 3], 0)
        .unwrap()
}

/// What a mod does at the end of a level's tick (`level_tick_post`).
fn discard(game: &mut Game<'_>, item: u32) {
    let entity = game.entity(item).unwrap();
    assert!(game.entity_remove(entity, RemovalReason::Discarded));
}

fn emeralds<'a>(stacks: impl IntoIterator<Item = &'a Option<ItemStack>>) -> u32 {
    let of = |s: &ItemStack| if &*s.item == EMERALD { s.count } else { 0 };
    stacks.into_iter().flatten().map(of).sum()
}

#[test]
#[ignore = "requires prepared vanilla data"]
fn a_hoppers_block_tick_leaves_a_removed_item() {
    with_remover(|remover| {
        with_game(|game| {
            level(game);
            for removed in [false, true] {
                // Fails where there is air already.
                game.run_command("setblock 5 100 8 minecraft:air");
                run(game, "setblock 5 100 8 minecraft:hopper");
                let item = drop_item(game, EMERALD, [5.5, 100.7, 8.5]);
                if removed {
                    remover.arm("prepare_hopper_transfer", item);
                }
                game.tick_block_entities().unwrap();
                assert!(remover.fired());
                let Some(BlockEntity::Chest(slots)) = game.world.block_entities.get(&HOPPER) else {
                    panic!("no hopper");
                };
                assert_eq!(emeralds(slots), u32::from(!removed), "removed: {removed}");
                game.native_removals_flush();
                assert!(game.dropped.is_empty());
            }
        });
    });
}

#[test]
#[ignore = "requires prepared vanilla data"]
fn a_hopper_minecart_leaves_a_removed_item() {
    with_game(|game| {
        level(game);
        for removed in [false, true] {
            run(
                game,
                "summon minecraft:hopper_minecart 2.5 100.0 8.5 {NoGravity:1b}",
            );
            let item = drop_item(game, EMERALD, [2.5, 100.8, 8.5]);
            if removed {
                discard(game, item);
            }
            game.tick_world(true).unwrap();
            assert_eq!(
                emeralds(&game.carts[0].items),
                u32::from(!removed),
                "removed: {removed}"
            );
            assert!(game.dropped.is_empty());
            run(game, "kill @e[type=minecraft:hopper_minecart]");
            game.native_removals_flush();
            game.dropped.clear();
        }
    });
}

/// A removed item neither swallows a live one, which would be lost, nor is added to it.
#[test]
#[ignore = "requires prepared vanilla data"]
fn a_removed_item_does_not_merge() {
    with_game(|game| {
        level(game);
        for (removed, left) in [(None, vec![2]), (Some(0), vec![1]), (Some(1), vec![1])] {
            game.dropped.clear();
            let items = [8.4, 8.6].map(|z| drop_item(game, EMERALD, [8.5, 100.0, z]));
            // `ItemEntity.tick` looks for neighbours every 40 ticks while it rests.
            for item in items {
                game.dropped_item_mut(item).unwrap().ticks = 39;
            }
            if let Some(i) = removed {
                discard(game, items[i]);
            }
            game.tick_world(true).unwrap();
            let counts: Vec<u32> = game.dropped.iter().map(|d| d.stack.count).collect();
            assert_eq!(counts, left, "removed: {removed:?}");
        }
    });
}

#[test]
#[ignore = "requires prepared vanilla data"]
fn a_player_leaves_a_removed_item() {
    with_remover(|remover| {
        with_guests(|game| {
            for conn in [12, 13] {
                let hub = &mut game.lan.as_mut().unwrap().hub;
                hub.update_guest(conn, |g| {
                    g.loaded = true;
                    g.load_timeout = 0;
                })
                .unwrap();
            }
            let mut wrong = Vec::new();
            for hook in [None, Some("player_tick_pre"), Some("item_picked_up")] {
                let item = drop_item(game, EMERALD, [3.0, 64.5, 5.0]);
                if let Some(hook) = hook {
                    remover.arm(hook, item);
                }
                game.tick_guests();
                assert!(remover.fired(), "{hook:?}");
                let guests = &mut game.lan.as_mut().unwrap().hub.guests;
                let taken: u32 = guests.iter().map(|g| emeralds(&g.inventory)).sum();
                if taken != u32::from(hook.is_none()) {
                    wrong.push(format!("removed in {hook:?}: {taken} taken"));
                }
                for i in 0..2 {
                    guests.update(i, |g| g.inventory.fill(None));
                }
                game.native_removals_flush();
                assert!(game.dropped.is_empty(), "{hook:?}");
            }
            assert!(wrong.is_empty(), "{wrong:#?}");
        });
    });
}

/// Every mob that picks items up, with an item that a mod removes while the mobs tick.
#[test]
#[ignore = "requires prepared vanilla data"]
fn mobs_leave_a_removed_item() {
    with_remover(|remover| {
        with_game(|game| {
            level(game);
            // Peaceful has no zombies.
            run(game, "difficulty hard");
            let cube = game.res.mob_types().get("minecraft:sulfur_cube").unwrap();
            let swallowed = cube.tempt.first().unwrap().to_string();
            let mut wrong = Vec::new();
            for (mob, data, item) in [
                ("villager", "", "minecraft:bread"),
                (
                    "piglin",
                    ",IsImmuneToZombification:1b",
                    "minecraft:gold_ingot",
                ),
                ("fox", "", "minecraft:apple"),
                ("dolphin", "", "minecraft:cod"),
                ("panda", "", "minecraft:bamboo"),
                (
                    "allay",
                    ",equipment:{mainhand:{id:\"minecraft:emerald\",count:1}}",
                    EMERALD,
                ),
                ("zombie", "", "minecraft:iron_helmet"),
                ("sulfur_cube", "", &*swallowed),
            ] {
                for removed in [false, true] {
                    game.mobs.clear();
                    run(
                        game,
                        &format!(
                            "summon minecraft:{mob} 2.5 100.0 8.5 \
                             {{NoAI:1b,NoGravity:1b,PersistenceRequired:1b,CanPickUpLoot:1b{data}}}"
                        ),
                    );
                    let id = drop_item(game, item, [2.5, 100.0, 8.5]);
                    if removed {
                        remover.arm("entity_tick_pre", id);
                    }
                    let before = game.pickups.made().get("item").copied();
                    game.tick_world(true).unwrap();
                    assert!(remover.fired(), "{mob}");
                    let took = game.pickups.made().get("item").copied() != before;
                    if took == removed {
                        wrong.push(format!("{mob}, removed: {removed}, took it: {took}"));
                    }
                    game.dropped.clear();
                }
            }
            assert!(wrong.is_empty(), "{wrong:#?}");
        });
    });
}
