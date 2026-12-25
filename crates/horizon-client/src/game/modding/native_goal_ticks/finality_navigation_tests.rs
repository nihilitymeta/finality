use super::*;
use crate::game::native_entity_refs::tests::with_game;
use finality_lua::{LuauRuntime, ScriptPackage, goals::LuauGoal};
use mod_api::{Goal, GoalContext, GoalFlags};
use std::sync::{Arc, Mutex};

#[test]
#[ignore = "requires prepared vanilla data"]
fn finality_cover_visibility_distinguishes_open_wall_gate_glass_and_unknown() {
    with_game(|game| {
        let stone = game
            .pack
            .assets
            .registry
            .default_state("minecraft:stone")
            .unwrap();
        let glass = game
            .pack
            .assets
            .registry
            .default_state("minecraft:glass")
            .unwrap();
        let air = game.world.air;
        game.world
            .chunks
            .insert((0, 0), Arc::new(horizon_client::chunk::Chunk::empty(0, 0)));
        for z in 0..16 {
            for x in 0..16 {
                game.world.set(x, 64, z, stone).unwrap();
            }
        }
        let kind = game.res.mob_types().get("minecraft:cow").unwrap().clone();
        let mut cow = Mob::new(9001, kind, Vec3::new(5.5, 65.0, 7.5), 0.0);
        let threat = [12.5, 66.2, 7.5];

        // Open floor: the line is clear.
        {
            let world = game.mob_world_base(&[]);
            let cx = GoalCx {
                blows: None,
                m: &mut cow,
                w: &world,
                host: game,
            };
            assert_eq!(
                cx.cover_visibility(threat, 1.2, &[[7, 65, 7]]),
                Some(vec![Some(false)])
            );
            assert_eq!(cx.cover_visibility(threat, 1.2, &[[7, 65, 7]; 17]), None);
        }

        // A wall occludes the near candidate; the far candidate is on the
        // threat's side and remains visible.
        for z in 0..16 {
            for y in 65..=68 {
                game.world.set(8, y, z, stone).unwrap();
            }
        }
        {
            let world = game.mob_world_base(&[]);
            let cx = GoalCx {
                blows: None,
                m: &mut cow,
                w: &world,
                host: game,
            };
            assert_eq!(
                cx.cover_visibility(threat, 1.2, &[[7, 65, 7], [9, 65, 7]]),
                Some(vec![Some(true), Some(false)])
            );
        }

        // A one-block gate restores the line through the wall.
        for y in 65..=68 {
            game.world.set(8, y, 7, air).unwrap();
        }
        {
            let world = game.mob_world_base(&[]);
            let cx = GoalCx {
                blows: None,
                m: &mut cow,
                w: &world,
                host: game,
            };
            assert_eq!(
                cx.cover_visibility(threat, 1.2, &[[7, 65, 7]]),
                Some(vec![Some(false)])
            );
        }

        // Glass is transparent to the same sight model.
        for z in 0..16 {
            for y in 65..=68 {
                game.world.set(8, y, z, glass).unwrap();
            }
        }
        {
            let world = game.mob_world_base(&[]);
            let cx = GoalCx {
                blows: None,
                m: &mut cow,
                w: &world,
                host: game,
            };
            assert_eq!(
                cx.cover_visibility(threat, 1.2, &[[7, 65, 7]]),
                Some(vec![Some(false)])
            );
        }

        // Leaving the loaded chunk is unknown, never confirmed cover.
        {
            let world = game.mob_world_base(&[]);
            let cx = GoalCx {
                blows: None,
                m: &mut cow,
                w: &world,
                host: game,
            };
            assert_eq!(
                cx.cover_visibility([20.5, 66.2, 7.5], 1.2, &[[15, 65, 7]]),
                Some(vec![None])
            );
            assert_eq!(
                cx.cover_visibility([1000.0, 66.2, 7.5], 1.2, &[[15, 65, 7]]),
                Some(vec![None])
            );
        }
    });
}

#[test]
#[ignore = "requires prepared vanilla data"]
fn finality_luau_goal_escapes_to_reachable_cover() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("scripts")).unwrap();
    std::fs::write(
        dir.path().join("scripts/herd.luau"),
        include_str!("../../../../../../finality/examples/herding/herd.luau"),
    )
    .unwrap();
    std::fs::write(
        dir.path().join("scripts/init.luau"),
        r#"
        local kit = require("@modkit")
        local Herd = require("@cover_probe/herd")
        local cow = kit.mod("cover_probe"):entity("minecraft:cow")
        cow:goals({{1, kit.Goal({
            name = "cover",
            flags = {"move"},
            can_use = function(self, mob)
                local area = mob:reachable_area(5, {
                    cover_from = vector.create(12.5, 66.2, 7.5),
                    cover_limit = 8,
                })
                local target = Herd.cover_target(area)
                if not target then return false end
                assert(target.x < 8)
                return mob:navigate_to(target, 1)
            end,
        })}})
        "#,
    )
    .unwrap();
    let runtime = Arc::new(Mutex::new(
        LuauRuntime::new(vec![ScriptPackage {
            mod_id: "cover_probe".into(),
            path: dir.path().to_owned(),
        }])
        .unwrap(),
    ));
    let mut goal = LuauGoal::new(
        runtime,
        "cover_probe".into(),
        "minecraft:cow".into(),
        "cover".into(),
        GoalFlags::MOVE,
    );
    with_game(|game| {
        let stone = game
            .pack
            .assets
            .registry
            .default_state("minecraft:stone")
            .unwrap();
        game.world
            .chunks
            .insert((0, 0), Arc::new(horizon_client::chunk::Chunk::empty(0, 0)));
        for z in 0..16 {
            for x in 0..16 {
                game.world.set(x, 64, z, stone).unwrap();
            }
            for y in 65..=68 {
                game.world.set(8, y, z, stone).unwrap();
            }
        }
        let kind = game.res.mob_types().get("minecraft:cow").unwrap().clone();
        let mut cow = Mob::new(9001, kind, Vec3::new(5.5, 65.0, 7.5), 0.0);
        cow.on_ground = true;
        let mut world = game.mob_world_base(&[]);
        world.goal_host = Some(game);
        let mut backend = GoalCx {
            blows: None,
            m: &mut cow,
            w: &world,
            host: game,
        };
        assert!(goal.can_use(&mut GoalContext::new(&mut backend)));
        let path = cow.ai.nav.path.as_ref().expect("cover route started");
        assert!(path.reached);
        assert!(path.target[0] < 8);
        assert_eq!(path.target[1], 65);
    });
}

#[test]
#[ignore = "requires prepared vanilla data"]
fn finality_hears_server_step() {
    if crate::game::native_entity_refs::tests::run_fresh_cases(
        "game::native_goal_ticks::finality_navigation_tests::finality_hears_server_step",
        "FINALITY_STEP_TEST",
        &["step"],
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("scripts")).unwrap();
    std::fs::write(
        dir.path().join("scripts/init.luau"),
        r#"
        local kit = require("@modkit")
        local cow = kit.mod("ears"):entity("minecraft:cow")
        cow:goals({{1, kit.Goal({
            name="listen", flags={"look"},
            can_use=function(self, mob)
                local events = mob:heard("minecraft:step")
                return #events == 1 and events[1].position.x == 3.5
            end,
        })}})
    "#,
    )
    .unwrap();
    finality_lua::register_packages(vec![ScriptPackage {
        mod_id: "ears".into(),
        path: dir.path().to_owned(),
    }]);
    mod_platform::testing::with_mods(vec![finality_lua::mod_entry()].into(), || {
        with_game(|game| {
            let rt = finality_lua::runtime().unwrap();
            let kind = game.res.mob_types().get("minecraft:cow").unwrap().clone();
            game.mobs
                .push(Mob::new(9002, kind.clone(), Vec3::new(3.5, 65., 7.5), 0.));
            let source = game.entity(9002).unwrap();
            assert!(game.entity_game_event(source, "minecraft:step"));
            let level = game.level(game.dim.id()).unwrap();
            rt.lock()
                .unwrap()
                .publish_population(vec![(level, vec![], vec![])]);
            let mut goal = LuauGoal::new(
                rt,
                "ears".into(),
                "minecraft:cow".into(),
                "listen".into(),
                GoalFlags::LOOK,
            );
            let mut cow = Mob::new(9001, kind, Vec3::new(5.5, 65., 7.5), 0.);
            let mut world = game.mob_world_base(&[]);
            world.goal_host = Some(game);
            let mut backend = GoalCx {
                blows: None,
                m: &mut cow,
                w: &world,
                host: game,
            };
            assert!(goal.can_use(&mut GoalContext::new(&mut backend)));
        });
    });
}

#[test]
#[ignore = "requires prepared vanilla data"]
fn finality_luau_goal_chooses_a_reachable_destination() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("scripts")).unwrap();
    std::fs::write(
        dir.path().join("scripts/init.luau"),
        r#"
        local kit = require("@modkit")
        local cow = kit.mod("nav_probe"):entity("minecraft:cow")
        cow:goals({{1, kit.Goal({
            name = "probe",
            flags = {"move"},
            can_use = function(self, mob)
                local eye = mob.eye_position
                assert(mob:can_see(eye + vector.create(0,0,3)))
                assert(not mob:can_see(eye - vector.create(0,0,3)))
                assert(mob:can_see(eye - vector.create(0,0,3), 8, 360))
                assert(not mob:can_see(eye + vector.create(4,0,0), 8, 360))
                local steps = mob:heard("minecraft:step")
                assert(#steps == 2 and steps[1].muffled and not steps[2].muffled)
                assert(math.abs(steps[1].strength * 4 - steps[2].strength) < 0.001)
                assert(#mob:heard(nil, 0.1) == 0)
                local area = mob:reachable_area(5, {
                    cover_from = vector.create(12.5, 66.2, 7.5),
                    cover_limit = 8,
                })
                assert(area and not area.truncated and area:cost(mob.position) == 0)
                local cover = area:cover()
                assert(cover and #cover > 0 and #cover <= 8)
                for _, candidate in ipairs(cover) do
                    assert(candidate.cover and not candidate.visible and not candidate.unknown)
                    assert(candidate.position.x < 8)
                    assert(candidate.cost and candidate.distance and candidate.progress)
                end
                local target = vector.create(9.5,65,7.5)
                assert(not area:contains(target))
                local p = area:best({toward=target})
                assert(p == vector.create(7.5,65,7.5))
                return mob:navigate_to(p, 1)
            end,
        })}})
        "#,
    )
    .unwrap();
    let runtime = LuauRuntime::new(vec![ScriptPackage {
        mod_id: "nav_probe".into(),
        path: dir.path().to_owned(),
    }])
    .unwrap();
    let runtime = Arc::new(Mutex::new(runtime));
    let mut goal = LuauGoal::new(
        runtime.clone(),
        "nav_probe".into(),
        "minecraft:cow".into(),
        "probe".into(),
        GoalFlags::MOVE,
    );
    with_game(|game| {
        let stone = game
            .pack
            .assets
            .registry
            .default_state("minecraft:stone")
            .unwrap();
        game.world
            .chunks
            .insert((0, 0), Arc::new(horizon_client::chunk::Chunk::empty(0, 0)));
        for z in 0..16 {
            for x in 0..16 {
                game.world.set(x, 64, z, stone).unwrap();
            }
            for y in 65..=68 {
                game.world.set(8, y, z, stone).unwrap();
            }
        }
        let kind = game.res.mob_types().get("minecraft:cow").unwrap().clone();
        let mut cow = Mob::new(9001, kind, Vec3::new(5.5, 65.0, 7.5), 0.0);
        {
            let rt = runtime.lock().unwrap();
            let level = game.level(game.dim.id()).unwrap();
            for (x, cause) in [(1.5, None), (9.5, Some(9002)), (5.5, Some(9001))] {
                rt.observe_game_event(level, "minecraft:step", [x, 65., 7.5], cause);
            }
            rt.publish_population(vec![(level, vec![], vec![])]);
        }
        cow.on_ground = true;
        let mut world = game.mob_world_base(&[]);
        world.goal_host = Some(game);
        let mut backend = GoalCx {
            blows: None,
            m: &mut cow,
            w: &world,
            host: game,
        };
        assert!(goal.can_use(&mut GoalContext::new(&mut backend)));
        let path = cow.ai.nav.path.as_ref().expect("native navigation started");
        assert!(path.reached);
        assert_eq!(path.target, [7, 65, 7]);
    });
}
