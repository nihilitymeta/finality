use super::*;
use crate::game::native_entity_refs::tests::with_game;
use finality_lua::{LuauRuntime, ScriptPackage, goals::LuauGoal};
use mod_api::{Goal, GoalContext, GoalFlags};
use std::sync::{Arc, Mutex};

#[test]
#[ignore = "requires prepared 26.3 data"]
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
                local area = mob:reachable_area(5)
                assert(area and not area.truncated and area:cost(mob.position) == 0)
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
    let mut goal = LuauGoal::new(
        Arc::new(Mutex::new(runtime)),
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
        cow.on_ground = true;
        let mut world = game.mob_world_base(&[]);
        world.goal_host = Some(game);
        let mut backend = GoalCx {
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
