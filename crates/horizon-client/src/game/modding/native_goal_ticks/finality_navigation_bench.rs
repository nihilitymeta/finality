//! Opt-in, single-threaded navigation timings against the integrated server.
//! Run in isolation with the fast profile; see finality/docs/navigation.md.
use super::*;
use crate::game::native_entity_refs::tests::with_game;
use finality_lua::{LuauRuntime, ScriptPackage, goals::LuauGoal};
use mod_api::{Goal, GoalContext, GoalFlags};
use std::sync::{Arc, Mutex};
use std::time::Instant;

const PERIOD: usize = 20;

// Each timed batch calls every goal. For staggered decisions the early return
// is in Luau, so we still pay the callback cost for all inactive agents.
const SCRIPT: &str = r#"
local kit = require("@modkit")
local cow = kit.mod("nav_bench"):entity("minecraft:cow")
local target = vector.create(38.5, 65, 31.5)
local goals = {}
local function add(name, decide)
    table.insert(goals, {#goals + 1, kit.Goal({
        name = name, flags = {"move"}, can_use = decide,
    })})
end
add("idle", function(self, mob) return true end)
add("pursuit", function(self, mob) return mob:navigate_to(target, 1) end)
local function wander(budget, period)
    return function(self, mob)
        if period > 1 and (mob.id + horizon.game_time()) % period ~= 0 then
            return true
        end
        local area = mob:reachable_area(budget)
        assert(area and not area.truncated)
        local p = area:choose_weighted((mob.id * 37 % 101) / 101, {
            min_cost = 3, direction = vector.create(1,0,0)
        })
        assert(p)
        return mob:navigate_to(p, 1)
    end
end
add("wander7", wander(7, 1))
add("wander12", wander(12, 1))
add("stagger12", wander(12, 20))
cow:goals(goals)
"#;

fn report(terrain: &str, case: &str, count: usize, mut ms: Vec<f64>, detail: &str) {
    ms.sort_by(f64::total_cmp);
    let n = ms.len();
    let mean = ms.iter().sum::<f64>() / n as f64;
    println!(
        "NAV,{terrain},{case},{count},{n},{mean:.4},{:.4},{:.4},{:.4},{detail}",
        ms[n / 2],
        ms[(95 * n).div_ceil(100) - 1],
        ms[n - 1]
    );
}

#[test]
#[ignore = "manual timing benchmark; requires prepared vanilla data"]
fn finality_navigation_groups() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("scripts")).unwrap();
    std::fs::write(dir.path().join("scripts/init.luau"), SCRIPT).unwrap();
    let runtime = Arc::new(Mutex::new(
        LuauRuntime::new(vec![ScriptPackage {
            mod_id: "nav_bench".into(),
            path: dir.path().to_owned(),
        }])
        .unwrap(),
    ));
    println!("NAV,terrain,case,mobs,samples,mean_ms,p50_ms,p95_ms,max_ms,detail");
    with_game(|game| {
        let stone = game
            .pack
            .assets
            .registry
            .default_state("minecraft:stone")
            .unwrap();
        for x in 0..4 {
            for z in 0..4 {
                game.world
                    .chunks
                    .insert((x, z), Arc::new(horizon_client::chunk::Chunk::empty(x, z)));
            }
        }
        for x in 0..64 {
            for z in 0..64 {
                game.world.set(x, 64, z, stone).unwrap();
            }
        }
        let kind = game.res.mob_types().get("minecraft:cow").unwrap().clone();
        // Permute the 10x10 grid so small groups sample several distances.
        let mut herd: Vec<_> = (0..100)
            .map(|i| {
                let slot = (37 * i + 44) % 100;
                let pos = Vec3::new(
                    24.5 + f64::from(slot % 10),
                    65.0,
                    26.5 + f64::from(slot / 10),
                );
                let mut cow = Mob::new(9000 + i, kind.clone(), pos, 0.0);
                cow.on_ground = true;
                cow
            })
            .collect();
        for terrain in ["flat", "gate", "sealed"] {
            if terrain != "flat" {
                for z in 0..64 {
                    if terrain == "sealed" || z != 31 {
                        for y in 65..=68 {
                            game.world.set(35, y, z, stone).unwrap();
                            // Raw fixture writes bypass sendBlockUpdated.
                            game.world.path_type_block_updated(
                                horizon_core::position::BlockPos::new(35, y, z),
                            );
                        }
                    }
                }
            }
            let mut world = game.mob_world_base(&[]);
            world.goal_host = Some(game);
            for budget in [7, 12, 24] {
                if terrain == "sealed" {
                    break;
                }
                let mut times = Vec::new();
                let mut stats = None;
                for sample in 0..46 {
                    let mut nodes = 0;
                    let mut truncated = 0;
                    let start = Instant::now();
                    for mob in &herd {
                        let limited = mob
                            .reachable_area(&world, budget as f32, &mut |_, _| nodes += 1)
                            .unwrap();
                        truncated += usize::from(limited);
                    }
                    let elapsed = start.elapsed().as_secs_f64() * 1000.;
                    assert_eq!(*stats.get_or_insert((nodes, truncated)), (nodes, truncated));
                    if sample >= 5 {
                        times.push(elapsed);
                    }
                }
                let (nodes, truncated) = stats.unwrap();
                report(
                    terrain,
                    &format!("scan{budget}"),
                    herd.len(),
                    times,
                    &format!("nodes={nodes} truncated={truncated}"),
                );
            }
            for case in ["idle", "pursuit", "wander7", "wander12", "stagger12"] {
                if terrain == "sealed" && case != "pursuit" {
                    continue;
                }
                let mut goals: Vec<_> = herd
                    .iter()
                    .map(|_| {
                        LuauGoal::new(
                            runtime.clone(),
                            "nav_bench".into(),
                            "minecraft:cow".into(),
                            case.into(),
                            GoalFlags::MOVE,
                        )
                    })
                    .collect();
                for count in [1, 10, 50, 100] {
                    let stagger = case == "stagger12";
                    if stagger && count != 100 {
                        continue;
                    }
                    let (warmup, samples) = if stagger {
                        (PERIOD, 5 * PERIOD)
                    } else {
                        (5, 41)
                    };
                    let mut times = Vec::new();
                    let mut reached = 0;
                    let mut decisions = 0;
                    for tick in 0..warmup + samples {
                        let group = &mut herd[..count];
                        // Force a fresh route rather than reusing the last path.
                        for cow in &mut *group {
                            cow.nav_stop();
                        }
                        runtime.lock().unwrap().tick_scheduler(Some(tick as u64));
                        let start = Instant::now();
                        for (m, goal) in group.iter_mut().zip(&mut goals) {
                            let mut backend = GoalCx { blows: None,
                                m,
                                w: &world,
                                host: game,
                            };
                            assert!(goal.can_use(&mut GoalContext::new(&mut backend)), "{case}");
                        }
                        let elapsed = start.elapsed().as_secs_f64() * 1000.;
                        if tick < warmup {
                            continue;
                        }
                        times.push(elapsed);
                        for cow in group {
                            let due = case != "idle"
                                && (!stagger || (cow.id as usize + tick) % PERIOD == 0);
                            assert_eq!(cow.ai.nav.path.is_some(), due, "{case}");
                            if let Some(path) = &cow.ai.nav.path {
                                if terrain != "flat" {
                                    assert!(path.nodes.iter().all(|p| {
                                        p.x != 35 || (terrain == "gate" && p.z == 31)
                                    }));
                                }
                                if case == "pursuit" {
                                    assert_eq!(path.target, [38, 65, 31]);
                                    if terrain == "sealed" {
                                        assert!(!path.reached);
                                    }
                                }
                                decisions += 1;
                                reached += usize::from(path.reached);
                            }
                        }
                    }
                    report(
                        terrain,
                        case,
                        count,
                        times,
                        &format!("reached={reached}/{decisions}"),
                    );
                }
            }
        }
    });
}

#[test]
#[ignore = "manual timing benchmark; requires prepared vanilla data"]
fn finality_cover_load() {
    println!("NAV,terrain,case,mobs,samples,mean_ms,p50_ms,p95_ms,max_ms,detail");
    with_game(|game| {
        let stone = game
            .pack
            .assets
            .registry
            .default_state("minecraft:stone")
            .unwrap();
        for x in 0..4 {
            for z in 0..4 {
                game.world
                    .chunks
                    .insert((x, z), Arc::new(horizon_client::chunk::Chunk::empty(x, z)));
            }
        }
        for x in 0..64 {
            for z in 0..64 {
                game.world.set(x, 64, z, stone).unwrap();
            }
        }
        for z in 0..64 {
            if z != 31 {
                for y in 65..=68 {
                    game.world.set(35, y, z, stone).unwrap();
                    game.world
                        .path_type_block_updated(horizon_core::position::BlockPos::new(35, y, z));
                }
            }
        }
        let kind = game.res.mob_types().get("minecraft:cow").unwrap().clone();
        let mut herd: Vec<_> = (0..500)
            .map(|i| {
                let slot = (37 * i + 44) % 500;
                let pos = Vec3::new(
                    24.5 + f64::from(slot % 10),
                    65.0,
                    1.5 + f64::from(slot / 10),
                );
                let mut cow = Mob::new(9000 + i, kind.clone(), pos, 0.0);
                cow.on_ground = true;
                cow
            })
            .collect();
        let world = game.mob_world_base(&[]);
        let threat = [40.5, 66.2, 31.5];
        for count in [100, 500] {
            let mut times = Vec::new();
            let mut stats = None;
            for sample in 0..16 {
                let mut rays = 0;
                let mut covered = 0;
                let mut truncated = 0;
                let start = Instant::now();
                for mob in &mut herd[..count] {
                    let mut nodes = Vec::new();
                    let limited = mob
                        .reachable_area(&world, 12.0, &mut |p, c| nodes.push((p, c)))
                        .unwrap();
                    let candidates = finality_nav::cover_candidates(&nodes, threat, 8);
                    let points: Vec<_> =
                        candidates.iter().map(|candidate| candidate.point).collect();
                    let cx = GoalCx {
                        blows: None,
                        m: &mut *mob,
                        w: &world,
                        host: game,
                    };
                    let statuses = cx.cover_visibility(threat, 1.2, &points).unwrap();
                    rays += points.len();
                    covered += statuses
                        .iter()
                        .filter(|status| **status == Some(true))
                        .count();
                    truncated += usize::from(limited);
                }
                let elapsed = start.elapsed().as_secs_f64() * 1000.0;
                let current = (rays, covered, truncated);
                assert_eq!(*stats.get_or_insert(current), current);
                if sample >= 5 {
                    times.push(elapsed);
                }
            }
            let (rays, covered, truncated) = stats.unwrap();
            assert!(rays > 0 && covered > 0);
            report(
                "gate",
                "cover8",
                count,
                times,
                &format!("rays={rays} covered={covered} truncated={truncated}"),
            );
        }
    });
}
