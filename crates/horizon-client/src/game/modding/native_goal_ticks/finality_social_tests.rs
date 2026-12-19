use super::*;
use crate::game::native_entity_refs::tests::with_game;
use finality_lua::{LuauRuntime, ScriptPackage, goals::LuauGoal, world_api::collect_all_entities};
use mod_api::{Goal, GoalContext, GoalFlags};
use std::sync::{Arc, Mutex};
use std::time::Instant;

#[test]
#[ignore = "requires prepared 26.3 data"]
fn finality_social_populated_goals() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("scripts")).unwrap();
    std::fs::write(
        dir.path().join("scripts/init.luau"),
        r#"
local kit = require("@modkit")
local cow = kit.mod("herd_probe"):entity("minecraft:cow")
cow:goals({{1, kit.Goal({
    name="social", flags={"move"},
    can_use=function(self, mob)
        local tick = horizon.ticks()
        assert(mob.dimension == "minecraft:overworld")
        if tick == 0 then
            mob:set_group("herd", "north")
            mob:set_group("family", tostring(math.floor(mob.id / 10)))
            self.id = mob:social_id()
            if mob.id == 9000 then
                assert(mob:emit_signal("alarm", {group="family", radius=32, duration=2}))
            end
            return #mob:signals() == 0
        end
        assert(self.id == mob:social_id())
        local family = mob:group_neighbors("family", 32)
        assert(family.count == 9 and family.center and family.spread > 0)
        assert(family.members[1].social_id ~= self.id and family.members[1].velocity)
        local alarms = mob:signals("alarm")
        local hears = tick <= 2 and mob.id > 9000 and mob.id < 9010
        assert(#alarms == (hears and 1 or 0))
        if tick == 1 then
            assert(mob:group_neighbors("herd", 32).count == 99)
            assert(mob:nearest("minecraft:cow", 3).social_id)
        end
        return true
    end,
})}})
"#,
    )
    .unwrap();
    let rt = Arc::new(Mutex::new(
        LuauRuntime::new(vec![ScriptPackage {
            mod_id: "herd_probe".into(),
            path: dir.path().to_owned(),
        }])
        .unwrap(),
    ));
    with_game(|game| {
        let kind = game.res.mob_types().get("minecraft:cow").unwrap().clone();
        let mut goals = Vec::new();
        for i in 0..100 {
            let p = Vec3::new(2.0 * f64::from(i % 10), 65., 2.0 * f64::from(i / 10));
            game.mobs.push(Mob::new(9000 + i, kind.clone(), p, 0.0));
            goals.push(LuauGoal::new(
                rt.clone(),
                "herd_probe".into(),
                "minecraft:cow".into(),
                "social".into(),
                GoalFlags::MOVE,
            ));
        }
        game.reset_entity_residency();
        let level = game.level(game.dim.id()).unwrap();
        let mut timings = Vec::new();
        for tick in 0..46 {
            let peers = collect_all_entities(game, level);
            assert_eq!(
                peers
                    .iter()
                    .filter(|p| (9000..9100).contains(&p.id))
                    .count(),
                100
            );
            {
                let runtime = rt.lock().unwrap();
                runtime.publish_population(vec![(level, vec![], peers)]);
                runtime.tick_scheduler(Some(tick));
            }
            let mut mobs = std::mem::take(&mut game.mobs);
            let mut world = game.mob_world_base(&[]);
            world.goal_host = Some(game);
            let start = Instant::now();
            for (cow, goal) in mobs
                .iter_mut()
                .filter(|m| (9000..9100).contains(&m.id))
                .zip(&mut goals)
            {
                let mut backend = GoalCx {
                    m: cow,
                    w: &world,
                    host: game,
                };
                assert!(
                    goal.can_use(&mut GoalContext::new(&mut backend)),
                    "tick {tick}, cow {}",
                    cow.id
                );
            }
            if tick >= 5 {
                timings.push(start.elapsed());
            }
            game.mobs = mobs;
        }
        timings.sort();
        println!(
            "100 Luau goals with nine family members each, median {:?}, p95 {:?}",
            timings[20], timings[38]
        );
    });
}
