//! A menu click and the menu's closing in one client tick. What the click predicted is the server's
//! to decide: in creative mode it was sent as creative edits too, which lost or doubled the items.
use super::super::tests::{connect_menu_test, spawn_menu_test};
use super::*;
use crate::game::native_entity_refs::tests::{run_fresh_cases, with_client_game, with_game};
use horizon_protocol::connection::ConnReader;
use std::time::{Duration, Instant};
use winit::keyboard::KeyCode;

const COBBLE: &str = "minecraft:cobblestone";
const DIRT: &str = "minecraft:dirt";
const CHEST: [i32; 3] = [2, -60, 0];

type Ops = Vec<(Option<usize>, i32, Input)>;

fn escape(game: &mut Game<'_>) {
    game.key_pressed(KeyCode::Escape, KeyCode::Escape).unwrap();
    assert_eq!(game.screen, Screen::Playing);
    assert!(game.remote.as_ref().unwrap().menu.as_ref().is_none());
}

fn stack(item: &str, count: u32) -> Option<ItemStack> {
    Some(ItemStack::new(item, count))
}

// With the integrated server, whose ticks the test runs by hand.

/// Every stack a player and the chest hold: (where, item, count), sorted.
type Held = Vec<(usize, String, u32)>;

fn held(inventory: &[Option<ItemStack>], chest: &[Option<ItemStack>]) -> Held {
    let of = |first: usize, stacks: &[Option<ItemStack>]| -> Held {
        stacks
            .iter()
            .enumerate()
            .filter_map(|(i, s)| s.as_ref().map(|s| (first + i, s.item.to_string(), s.count)))
            .collect()
    };
    [of(0, inventory), of(300, chest)].concat()
}

fn server<T: Send + 'static>(
    game: &Game<'_>,
    f: impl FnOnce(&mut Game<'_>) -> T + Send + 'static,
) -> T {
    game.integrated.as_ref().unwrap().call(f).unwrap()
}

fn run(game: &Game<'_>, lines: Vec<String>) {
    server(game, move |server| {
        for line in lines {
            // There may be nothing to take away.
            let ran = server.run_command(&line);
            assert!(ran || line.ends_with("minecraft:air"), "{line}");
        }
    });
}

fn on_server(game: &Game<'_>) -> Held {
    server(game, |server| {
        let guest = &server.lan.as_ref().unwrap().hub.guests[0];
        assert!(guest.offhand.is_none());
        let [x, y, z] = CHEST;
        let chest = server.world.block_entities.get(&(x, y, z)).unwrap();
        held(&guest.inventory, &chest.slots())
    })
}

/// One tick of the client, as its main loop runs it.
fn client_tick(game: &mut Game<'_>) {
    game.update_world();
    game.poll_before_client_tick().unwrap();
    game.tick().unwrap();
}

fn server_tick(game: &Game<'_>) {
    game.integrated.as_ref().unwrap().export_tick().unwrap();
}

/// Ticks both sides until `done`.
fn until(game: &mut Game<'_>, what: &str, mut done: impl FnMut(&mut Game<'_>) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !done(game) {
        assert!(Instant::now() < deadline, "never: {what}");
        server_tick(game);
        std::thread::sleep(Duration::from_millis(1));
        client_tick(game);
    }
}

/// Ticks both sides until the server has read all the client sent so far, and a little on.
fn settle(game: &mut Game<'_>) {
    game.selected = if game.selected == 8 { 7 } else { 8 };
    let selected = game.selected;
    until(game, "the server reads the client's packets", |game| {
        server(game, move |server| {
            server.lan.as_ref().unwrap().hub.guests[0].selected == selected
        })
    });
    for _ in 0..4 {
        server_tick(game);
        std::thread::sleep(Duration::from_millis(1));
        client_tick(game);
    }
}

/// The player in `mode` in front of an open chest, with these stacks in both.
fn open_chest(game: &mut Game<'_>, mode: &str, inventory: &str, chest: &str) {
    let [x, y, z] = CHEST;
    let mut lines = vec![
        format!("gamemode {mode} @a"),
        "clear @a".into(),
        format!("setblock {x} {y} {z} minecraft:air"),
        format!("setblock {x} {y} {z} minecraft:chest"),
        "tp @a 0.5 -60 0.5".into(),
    ];
    let mut set = |target: &str, slots: &str, container: &str| {
        for (slot, item) in slots.split(' ').filter_map(|s| s.split_once('=')) {
            let (item, count) = item.split_once('*').unwrap();
            lines.push(format!(
                "item replace {target} {container}.{slot} with {item} {count}"
            ));
        }
    };
    set("entity @a", inventory, "hotbar");
    set(&format!("block {x} {y} {z}"), chest, "container");
    server(game, |server| {
        // Nothing to clear is a failed command.
        server.lan.as_mut().unwrap().hub.guests.update(0, |g| {
            g.inventory[35] = stack(DIRT, 1);
        });
    });
    run(game, lines);
    settle(game);
    assert_eq!(game.creative, mode == "creative");
    game.remote.as_mut().unwrap().use_target = Some(CHEST);
    let sequence = game.next_sequence();
    game.send(S::UseItemOn(play::UseItemOn {
        hand: 0,
        pos: CHEST,
        face: 1,
        cursor: [0.5, 0.875, 0.5],
        inside: false,
        world_border: false,
        sequence,
    }));
    until(game, "the chest opens with its stacks", |game| {
        let now = on_server(game);
        game.remote.as_ref().unwrap().menu.as_ref().is_some() && on_client(game) == now
    });
}

fn on_client(game: &mut Game<'_>) -> Held {
    let chest: Vec<_> = (300..327).map(|slot| game.slot_view(slot)).collect();
    held(&game.inventory[..36], &chest)
}

/// Pick-up, Shift-click out and in, a hotbar key, drops from both sides and a drag: the click, and
/// what the server holds once it and the close are through. `inventory` and `chest` are
/// `SLOT=ITEM*COUNT` lists.
fn clicks() -> Vec<(&'static str, &'static str, &'static str, Ops, Held)> {
    let at = |slot: usize, item: &str, count: u32| (slot, item.to_owned(), count);
    let one = |slot, button, input| vec![(Some(slot), button, input)];
    vec![
        (
            "pick up",
            "0=minecraft:cobblestone*64",
            "",
            one(0, 0, Input::Pickup),
            vec![at(0, COBBLE, 64)],
        ),
        (
            "pick up out of the chest",
            "",
            "0=minecraft:cobblestone*64",
            one(300, 0, Input::Pickup),
            vec![at(0, COBBLE, 64)],
        ),
        (
            "shift-click out",
            "",
            "0=minecraft:cobblestone*64",
            one(300, 0, Input::QuickMove),
            vec![at(8, COBBLE, 64)],
        ),
        (
            "shift-click in",
            "0=minecraft:cobblestone*64",
            "",
            one(0, 0, Input::QuickMove),
            vec![at(300, COBBLE, 64)],
        ),
        (
            "swap with a hotbar key",
            "3=minecraft:dirt*5",
            "0=minecraft:cobblestone*64",
            one(300, 3, Input::Swap),
            vec![at(3, COBBLE, 64), at(300, DIRT, 5)],
        ),
        (
            "drop one",
            "0=minecraft:cobblestone*64",
            "",
            one(0, 0, Input::Throw),
            vec![at(0, COBBLE, 63)],
        ),
        (
            "drop a stack out of the chest",
            "",
            "0=minecraft:cobblestone*64 1=minecraft:dirt*5",
            one(300, 1, Input::Throw),
            vec![at(301, DIRT, 5)],
        ),
        (
            "drag over three slots",
            "0=minecraft:cobblestone*64",
            "",
            vec![
                (Some(0), 0, Input::Pickup),
                (None, 0, Input::QuickCraft),
                (Some(4), 1, Input::QuickCraft),
                (Some(300), 1, Input::QuickCraft),
                (Some(301), 1, Input::QuickCraft),
                (None, 2, Input::QuickCraft),
            ],
            // The one left on the cursor goes back into the inventory.
            vec![at(4, COBBLE, 22), at(300, COBBLE, 21), at(301, COBBLE, 21)],
        ),
    ]
}

fn open_integration(game: &mut Game<'_>, world: &str) {
    game.settings.render_distance = 2;
    game.settings.simulation_distance = 2;
    let options = horizon_client::title::WorldOptions {
        world_type: horizon_client::save::WorldPreset::Flat,
        ..Default::default()
    };
    game.open_integrated(world, Some(world), Some(1), true, Some(&options))
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(120);
    while !game
        .remote
        .as_ref()
        .is_some_and(|r| r.loaded_sent && !r.level_load.is_active())
        || game.player.is_none()
    {
        assert!(Instant::now() < deadline, "the world never loaded");
        client_tick(game);
        std::thread::sleep(Duration::from_millis(5));
    }
    game.integrated.as_ref().unwrap().export_clock(true);
}

fn cursor_count(game: &Game<'_>) -> u32 {
    game.carried.as_ref().map_or(0, |stack| stack.count)
}

/// Windows on both sides still own just one copy. A mode packet can cross a
/// click already on the wire, and a late cursor update can cross the picker.
#[test]
#[ignore = "requires prepared vanilla data"]
fn mode_changes_do_not_copy_or_lose_a_survival_cursor() {
    if run_fresh_cases(
        "game::remote::player_state::finality_creative_close_tests::mode_changes_do_not_copy_or_lose_a_survival_cursor",
        "FINALITY_CREATIVE_CURSOR_TEST",
        &["cursor"],
    ) {
        return;
    }
    with_client_game(|game| {
        use horizon_client::command::args::GameMode;
        open_integration(game, "cursor");
        for (source, button, how) in [
            (0, 0, "command"),
            (4, 1, "switcher"),
            (15, 0, "round trip"),
            (3, 0, "late left"),
            (5, 1, "late right"),
        ] {
            let slot = if source < 9 {
                format!("hotbar.{source}")
            } else {
                format!("inventory.{}", source - 9)
            };
            run(
                game,
                vec![
                    "gamemode survival @a".into(),
                    format!("item replace entity @a {slot} with {COBBLE} 64"),
                ],
            );
            settle(game);
            game.open_player_inventory();
            if how.starts_with("late") {
                // Server already switched; the client has not read any of
                // its recovery or mode packets when it sends the old click.
                run(game, vec!["gamemode creative @a".into()]);
                assert_eq!(game.screen, Screen::Inventory);
            }
            assert!(game.menu_ops(&[(Some(source), button, Input::Pickup)]));
            let on_cursor = if button == 0 { 64 } else { 32 };
            assert_eq!(cursor_count(game), on_cursor);
            if !how.starts_with("late") {
                settle(game);
                assert_eq!(
                    on_server_cursor(game),
                    (64 - on_cursor, on_cursor, 0),
                    "{how}"
                );
            }
            match how {
                "switcher" => game.change_game_mode(GameMode::Creative),
                "round trip" => run(
                    game,
                    vec!["gamemode creative @a".into(), "gamemode survival @a".into()],
                ),
                "command" => run(game, vec!["gamemode creative @a".into()]),
                _ => {}
            }
            settle(game);
            assert_eq!(
                game.screen,
                if how == "round trip" {
                    Screen::Inventory
                } else {
                    Screen::Creative
                },
                "{how}"
            );
            assert_eq!(cursor_count(game), 0, "{how}");
            assert_eq!(on_server_cursor(game), (64, 0, 0), "{how}: before close");
            escape(game);
            settle(game);
            assert_eq!(on_server_cursor(game), (64, 0, 0), "{how}: after close");
            assert_eq!(
                game.inventory
                    .iter()
                    .flatten()
                    .filter(|s| &*s.item == COBBLE)
                    .map(|s| s.count)
                    .sum::<u32>(),
                64,
                "{how}"
            );
            run(game, vec!["clear @a".into()]);
            settle(game);
        }

        // Occupy the slot the pickup left empty: the overflow belongs to
        // the server too. The transition drops the stack once, not on close.
        server(game, |server| {
            let host = server.lan.as_mut().unwrap();
            host.hub.guests.update(0, |g| {
                g.inventory[..36].fill(stack(DIRT, 64));
                g.inventory[4] = stack(COBBLE, 64);
            });
            host.hub.send_inventory(0);
        });
        run(game, vec!["gamemode survival @a".into()]);
        settle(game);
        game.open_player_inventory();
        assert!(game.menu_ops(&[(Some(4), 0, Input::Pickup)]));
        settle(game);
        assert_eq!(on_server_cursor(game), (0, 64, 0));
        run(
            game,
            vec![
                format!("item replace entity @a hotbar.4 with {DIRT} 64"),
                "gamemode creative @a".into(),
            ],
        );
        settle(game);
        assert_eq!(cursor_count(game), 0);
        assert_eq!(on_server_cursor(game), (0, 0, 64));
        escape(game);
        settle(game);
        assert_eq!(on_server_cursor(game), (0, 0, 64));

        server(game, |g| g.dropped.retain(|e| &*e.stack.item != COBBLE));

        // A chest has its own cursor; only its actual close returns it.
        open_chest(game, "survival", "", "0=minecraft:cobblestone*64");
        assert!(game.menu_ops(&[(Some(300), 0, Input::Pickup)]));
        run(game, vec!["gamemode creative @a".into()]);
        settle(game);
        assert_eq!(game.screen, Screen::Inventory);
        assert_eq!(cursor_count(game), 64);
        assert_eq!(on_server_cursor(game), (0, 64, 0));
        escape(game);
        settle(game);
        assert_eq!(on_server_cursor(game), (64, 0, 0));
        game.leave_server(None).unwrap();
    });
}

fn on_server_cursor(game: &Game<'_>) -> (u32, u32, u32) {
    fn count(s: &ItemStack) -> u32 {
        if &*s.item == COBBLE { s.count } else { 0 }
    }
    server(game, |g| {
        let guest = &g.lan.as_ref().unwrap().hub.guests[0];
        (
            guest.inventory.iter().flatten().map(count).sum(),
            guest.carried.as_ref().map_or(0, count),
            g.dropped.iter().map(|e| count(&e.stack)).sum(),
        )
    })
}

/// The game's own chest, through the integrated server: whatever is clicked, closing the chest in the
/// same tick ends with the same stacks in creative as in survival, and the client shows them.
#[test]
#[ignore = "requires prepared vanilla data"]
fn a_click_and_a_close_in_one_tick_keep_every_item() {
    if run_fresh_cases(
        "game::remote::player_state::finality_creative_close_tests::a_click_and_a_close_in_one_tick_keep_every_item",
        "FINALITY_CREATIVE_CLOSE_TEST",
        &["close"],
    ) {
        return;
    }
    with_client_game(|game| {
        open_integration(game, "close");

        let mut wrong = Vec::new();
        for mode in ["survival", "creative"] {
            for (name, inventory, chest, ops, want) in clicks() {
                let mut check = |game: &mut Game<'_>, how: &str, want: &Held, shown: bool| {
                    let (server, client) = (on_server(game), held(&game.inventory[..36], &[]));
                    let inventory: Held = want.iter().filter(|s| s.0 < 300).cloned().collect();
                    if server != *want || shown && client != inventory {
                        wrong.push(format!(
                            "{mode}, {name}, {how}: server {server:?}, client {client:?}, want {want:?}"
                        ));
                    }
                };

                // Escape in the tick of the click.
                open_chest(game, mode, inventory, chest);
                assert!(game.menu_ops(&ops), "{name}");
                escape(game);
                client_tick(game);
                settle(game);
                check(game, "Escape", &want, true);

                // The same with a server that answers only some ticks later.
                open_chest(game, mode, inventory, chest);
                assert!(game.menu_ops(&ops), "{name}");
                escape(game);
                for _ in 0..5 {
                    client_tick(game);
                }
                settle(game);
                check(game, "Escape and a slow server", &want, true);

                // The chest was emptied, and the server refuses what the client saw in it.
                if chest == "0=minecraft:cobblestone*64" {
                    open_chest(game, mode, inventory, chest);
                    let [x, y, z] = CHEST;
                    run(
                        game,
                        vec![format!(
                            "item replace block {x} {y} {z} container.0 with minecraft:air"
                        )],
                    );
                    assert!(game.menu_ops(&ops), "{name}");
                    escape(game);
                    client_tick(game);
                    settle(game);
                    let left: Held = want.iter().filter(|s| s.1 != COBBLE).cloned().collect();
                    // Its answer names the closed chest, which the client no longer takes: it shows
                    // the stack until the slot changes, in survival too.
                    check(game, "refused", &left, false);
                }

                // The server closes the chest itself, before the click reaches it.
                open_chest(game, mode, inventory, chest);
                let before = on_server(game);
                server(game, |server| {
                    let conn = server.lan.as_ref().unwrap().hub.guests[0].conn;
                    server.guest_close_menus_and_tell(conn);
                });
                assert!(game.menu_ops(&ops), "{name}");
                let deadline = Instant::now() + Duration::from_secs(10);
                while game.remote.as_ref().unwrap().menu.as_ref().is_some() {
                    assert!(Instant::now() < deadline, "the server's close never came");
                    game.poll_remote().unwrap();
                }
                client_tick(game);
                settle(game);
                check(game, "closed by the server", &before, false);
            }
        }
        assert!(
            wrong.is_empty(),
            "{} wrong:\n{}",
            wrong.len(),
            wrong.join("\n")
        );
        game.leave_server(None).unwrap();
    });
}

// Against a server of packets only, which reads what the client sends.

/// What the client sent since the last call: the creative edits (slot, item, count) and how many
/// container clicks. Ends with an ordered packet, so absence never depends on a timeout.
fn sent(game: &Game<'_>, reader: &mut ConnReader) -> (Vec<(i16, u32)>, usize) {
    game.send(S::ClientTickEnd(Empty));
    let (mut edits, mut clicks) = (Vec::new(), 0);
    loop {
        let (id, body) = reader.recv().unwrap();
        match S::decode(id, &body).unwrap() {
            S::ClientTickEnd(_) => return (edits, clicks),
            S::SetCreativeModeSlot(p) => {
                edits.push((p.slot, p.item.map_or(0, |s| s.count as u32)));
            }
            S::ContainerClick(_) => clicks += 1,
            _ => {}
        }
    }
}

fn set_creative(game: &mut Game<'_>, creative: bool) {
    game.handle_packet(C::PlayerAbilities(play::PlayerAbilities {
        flags: if creative { 13 } else { 0 },
        flying_speed: 0.05,
        walking_speed: 0.1,
    }))
    .unwrap();
}

fn join(game: &mut Game<'_>) -> play::SpawnInfo {
    let mut spawn = spawn_menu_test(game);
    spawn.game_type = 1;
    place(game);
    game.set_mode_id(1);
    set_creative(game, true);
    game.screen = Screen::Playing;
    spawn
}

fn place(game: &mut Game<'_>) {
    game.handle_packet(C::PlayerPosition(play::PlayerPosition {
        teleport: 1,
        position: [0.5, 65.0, 0.5],
        delta: [0.0; 3],
        yaw: 0.0,
        pitch: 0.0,
        relatives: 0,
    }))
    .unwrap();
    game.remote.as_mut().unwrap().loaded_sent = true;
}

/// Window `container` of the server opens: a chest with a stack in its first slot, one in the first
/// slot of the hotbar.
fn open_window(game: &mut Game<'_>, container: i32) {
    let menu = {
        let r = game.remote.as_ref().unwrap();
        let menus = r.builtin.get("minecraft:menu").unwrap();
        menus.id("minecraft:generic_9x3").unwrap()
    };
    game.handle_packet(C::OpenScreen(play::OpenScreen {
        container,
        menu,
        title: horizon_core::nbt::Tag::String("Chest".into()),
    }))
    .unwrap();
    let mut items = vec![None; 63];
    items[0] = game.to_network(&stack(COBBLE, 64));
    items[54] = game.to_network(&stack(DIRT, 5));
    game.handle_packet(C::ContainerSetContent(play::ContainerSetContent {
        container,
        state: 1,
        items,
        carried: None,
    }))
    .unwrap();
    assert_eq!(game.inventory[0], stack(DIRT, 5));
}

/// However the menu closes after a click, in the same tick, no creative edit is sent for it, in that
/// tick or a later one.
#[test]
#[ignore = "requires prepared vanilla data"]
fn a_click_is_no_creative_edit_however_the_menu_closes() {
    with_game(|game| {
        let (mut reader, _writer) = connect_menu_test(game);
        let spawn = join(game);
        for how in [
            "Escape",
            "server",
            "next window",
            "respawn",
            "dimension",
            "death",
        ] {
            for (name, _, _, ops, _) in clicks() {
                open_window(game, 12);
                game.remote_send_state(0);
                assert_eq!(sent(game, &mut reader), (vec![], 0), "{how}, {name}");
                let before = game.creative_stacks();
                assert!(game.menu_ops(&ops));
                let predicted = game.creative_stacks() != before || game.carried.is_some();
                let respawn = |level: &str| {
                    let mut spawn = spawn.clone();
                    spawn.dimension = level.into();
                    C::Respawn(play::Respawn { spawn, keep: 3 })
                };
                match how {
                    "Escape" => escape(game),
                    "server" => game
                        .handle_packet(C::ContainerClose(play::ContainerClose { container: 12 }))
                        .unwrap(),
                    "next window" => open_window(game, 13),
                    "respawn" => game.handle_packet(respawn("minecraft:overworld")).unwrap(),
                    "dimension" => {
                        game.handle_packet(respawn("minecraft:the_nether")).unwrap();
                        game.remote_send_state(0);
                        game.handle_packet(respawn("minecraft:overworld")).unwrap();
                    }
                    _ => {
                        game.handle_packet(C::PlayerCombatKill(play::PlayerCombatKill {
                            id: 7,
                            message: horizon_core::nbt::Tag::String("died".into()),
                        }))
                        .unwrap();
                        game.remote_send_state(0);
                        game.handle_packet(respawn("minecraft:overworld")).unwrap();
                    }
                }
                place(game);
                game.remote_send_state(0);
                game.remote_send_state(0);
                // Nor when a real edit flushes what changed.
                game.send_creative_slots();
                assert_eq!(
                    sent(game, &mut reader),
                    (vec![], ops.len()),
                    "{how}, {name} (predicted: {predicted})"
                );
                if how == "next window" {
                    escape(game);
                }
            }
        }
        // Leaving sends nothing on the way out either.
        open_window(game, 12);
        assert!(game.menu_ops(&[(Some(0), 0, Input::Pickup)]));
        game.leave_server(None).unwrap();
        while let Ok((id, body)) = reader.recv() {
            assert!(!matches!(
                S::decode(id, &body).unwrap(),
                S::SetCreativeModeSlot(_)
            ));
        }
    });
}

/// After such a close the player's own edits go out, before and after the server answered, and its
/// late answer is no edit either.
#[test]
#[ignore = "requires prepared vanilla data"]
fn creative_edits_after_a_close_are_sent() {
    with_game(|game| {
        let (mut reader, _writer) = connect_menu_test(game);
        join(game);
        open_window(game, 12);
        assert!(game.menu_ops(&[(Some(0), 0, Input::QuickMove)]));
        assert_eq!(game.inventory[0], None);
        escape(game);
        // In the tick of the close: a stack put down in the creative inventory, beside the slot
        // the click emptied and in it.
        for slot in [3, 0] {
            game.screen = Screen::Creative;
            game.carried = stack(COBBLE, 7);
            assert!(game.click_open_inventory(Some(slot), 0, Input::Pickup));
            assert_eq!(game.inventory[slot], stack(COBBLE, 7));
            game.remote_send_state(0);
            assert_eq!(
                sent(game, &mut reader).0,
                [(36 + slot as i16, 7)],
                "slot {slot}"
            );
        }
        game.screen = Screen::Playing;
        // The server refused the click, says so late, and the client takes it.
        let refused = game.to_network(&stack(DIRT, 5));
        game.handle_packet(C::ContainerSetSlot(play::ContainerSetSlot {
            container: 0,
            state: 2,
            slot: 36,
            item: refused,
        }))
        .unwrap();
        assert_eq!(game.inventory[0], stack(DIRT, 5));
        game.remote_send_state(0);
        assert_eq!(sent(game, &mut reader).0, []);
        // An edit after the answer.
        game.screen = Screen::Creative;
        game.carried = None;
        assert!(game.click_open_inventory(Some(0), 0, Input::Pickup));
        game.remote_send_state(0);
        assert_eq!(sent(game, &mut reader).0, [(36, 0)]);
        game.carried = None;

        // A loaded toolbar and Shift on Destroy Item send every slot they set, also those a click
        // left as they set them, and with a menu that opens in the same tick.
        open_window(game, 12);
        assert!(game.menu_ops(&[(Some(0), 0, Input::QuickMove)]));
        escape(game);
        game.inventory[1] = stack(DIRT, 2);
        game.send_creative_slots_set(0..9);
        open_window(game, 13);
        game.remote_send_state(0);
        let want: Vec<_> = (36..45)
            .map(|slot| (slot, if slot == 37 { 2 } else { 0 }))
            .collect();
        assert_eq!(sent(game, &mut reader).0, want);
    });
}

/// A click in the player's own inventory in survival, and creative mode on in the same tick: still the
/// server's click.
#[test]
#[ignore = "requires prepared vanilla data"]
fn a_survival_click_is_no_edit_once_in_creative() {
    with_game(|game| {
        let (mut reader, _writer) = connect_menu_test(game);
        join(game);
        open_window(game, 12);
        escape(game);
        game.set_mode_id(0);
        set_creative(game, false);
        game.screen = Screen::Inventory;
        assert!(game.menu_ops(&[(Some(0), 0, Input::QuickMove)]));
        assert_eq!(game.inventory[0], None);
        game.set_mode_id(1);
        set_creative(game, true);
        game.remote_send_state(0);
        assert_eq!(sent(game, &mut reader), (vec![], 1));
    });
}

/// A mode notification reaches the picker before the returned slot or an
/// outstanding click's cursor packet; even a click then cannot spend that copy.
#[test]
#[ignore = "requires prepared vanilla data"]
fn creative_click_before_cursor_recovery_cannot_copy_the_stack() {
    with_game(|game| {
        let (mut reader, _writer) = connect_menu_test(game);
        join(game);
        open_window(game, 12);
        escape(game);
        game.set_mode_id(0);
        set_creative(game, false);
        game.screen = Screen::Inventory;
        assert!(game.menu_ops(&[(Some(0), 1, Input::Pickup)]));
        let held = game.to_network(&game.carried);
        game.set_mode_id(1);
        set_creative(game, true);
        assert_eq!(cursor_count(game), 0);
        game.handle_packet(C::SetCursorItem(play::SetCursorItem { item: held }))
            .unwrap();
        assert!(game.menu_ops(&[(Some(1), 0, Input::Pickup)]));
        game.remote_send_state(0);
        assert_eq!(sent(game, &mut reader), (vec![], 1));
        assert!(game.inventory[1].is_none());
    });
}
