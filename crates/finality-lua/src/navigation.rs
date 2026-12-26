//! Goal-only navigation reads. No world or mob references escape lua.scope.
use crate::goals::Call;
use crate::runtime::vec3_to_lua;
use finality_nav::{CoverCandidate, MAX_COST, Point, Preferences, center, cover_candidates};
use mlua::{Error, MultiValue, Result, Table, UserData, UserDataFields, UserDataMethods, Vector};

use std::cell::RefCell;

struct Area {
    nodes: Vec<(Point, f32)>,
    truncated: bool,
    cover: Option<Vec<CoverEvidence>>,
}

struct CoverEvidence {
    candidate: CoverCandidate,
    visibility: Option<bool>,
}

fn coordinates(v: Vector) -> Result<[f64; 3]> {
    let xyz = [v.x(), v.y(), v.z()];
    if !xyz.iter().all(|n| n.is_finite()) {
        return Err(Error::runtime("expected a finite vector"));
    }
    Ok(xyz.map(f64::from))
}

fn preferences(options: Option<Table>) -> Result<Preferences> {
    let Some(t) = options else {
        return Ok(Preferences::default());
    };
    let vector = |name: &str| t.get::<Option<Vector>>(name)?.map(coordinates).transpose();
    let min_cost = t.get::<Option<f32>>("min_cost")?.unwrap_or(0.0);
    if !(0.0..=MAX_COST).contains(&min_cost) {
        return Err(Error::runtime("min_cost must be between 0 and 32"));
    }
    Ok(Preferences {
        min_cost,
        direction: vector("direction")?,
        toward: vector("toward")?,
        away: vector("away")?,
    })
}

fn cover_options(options: Option<Table>) -> Result<Option<([f64; 3], usize)>> {
    let Some(t) = options else {
        return Ok(None);
    };
    let limit = t.get::<Option<usize>>("cover_limit")?.unwrap_or(8);
    if !(1..=16).contains(&limit) {
        return Err(Error::runtime("cover_limit must be between 1 and 16"));
    }
    let Some(threat) = t
        .get::<Option<Vector>>("cover_from")?
        .map(coordinates)
        .transpose()?
    else {
        return Ok(None);
    };
    Ok(Some((threat, limit)))
}

fn cover_table(lua: &mlua::Lua, area: &Area) -> Result<Option<Table>> {
    let Some(evidence) = &area.cover else {
        return Ok(None);
    };
    let out = lua.create_table_with_capacity(evidence.len(), 0)?;
    for (index, entry) in evidence.iter().enumerate() {
        let record = lua.create_table_with_capacity(0, 7)?;
        record.set("position", vec3_to_lua(center(entry.candidate.point)))?;
        record.set("cost", entry.candidate.cost)?;
        record.set("distance", entry.candidate.distance)?;
        record.set("progress", entry.candidate.progress)?;
        record.set("cover", entry.visibility == Some(true))?;
        record.set("visible", entry.visibility == Some(false))?;
        record.set("unknown", entry.visibility.is_none())?;
        out.set(index + 1, record)?;
    }
    Ok(Some(out))
}

impl Area {
    fn cost(&self, position: Vector) -> Result<Option<f32>> {
        let block = coordinates(position)?.map(|n| n.floor() as i32);
        Ok(self.nodes.iter().find(|(p, _)| *p == block).map(|v| v.1))
    }
}

impl UserData for Area {
    fn add_fields<F: UserDataFields<Self>>(fields: &mut F) {
        fields.add_field_method_get("truncated", |_, area| Ok(area.truncated));
        fields.add_field_method_get("count", |_, area| Ok(area.nodes.len()));
    }

    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_method("cost", |_, area, p: Vector| area.cost(p));
        methods.add_method("contains", |_, area, p: Vector| Ok(area.cost(p)?.is_some()));
        methods.add_method("positions", |lua, area, ()| {
            lua.create_sequence_from(area.nodes.iter().map(|&(p, _)| vec3_to_lua(center(p))))
        });
        methods.add_method("cover", |lua, area, ()| cover_table(lua, area));
        methods.add_method("best", |_, area, options: Option<Table>| {
            Ok(preferences(options)?
                .choose(&area.nodes, None)
                .map(center)
                .map(vec3_to_lua))
        });
        methods.add_method(
            "choose_weighted",
            |_, area, (draw, options): (f64, Option<Table>)| {
                if !(0.0..1.0).contains(&draw) {
                    return Err(Error::runtime("draw must be in [0, 1)"));
                }
                Ok(preferences(options)?
                    .choose(&area.nodes, Some(draw))
                    .map(center)
                    .map(vec3_to_lua))
            },
        );
    }
}

pub(crate) fn reachable_area(
    call: Call<'_>,
    used: &RefCell<bool>,
    read: impl Fn(f32, &mut dyn FnMut(Point, f32)) -> Option<bool>,
    probe: impl Fn([f64; 3], f32, &[[i32; 3]]) -> Option<Vec<Option<bool>>>,
    eye_height: f32,
) -> Result<MultiValue> {
    call.invoke(|lua, (_, cost, options): (Table, f32, Option<Table>)| {
        let mut used = used.try_borrow_mut().map_err(|_| Error::RecursiveMutCallback)?;
        if !(0.0..=MAX_COST).contains(&cost) {
            return Err(Error::runtime("travel budget must be between 0 and 32"));
        }
        if *used {
            return Err(Error::runtime(
                "reuse the reachable area within this goal callback",
            ));
        }
        let cover_request = cover_options(options)?;
        *used = true;
        let mut nodes = Vec::new();
        let Some(truncated) = read(cost, &mut |p, c| nodes.push((p, c))) else {
            return Ok(None);
        };
        let cover = cover_request.map(|(threat, limit)| {
            let candidates = cover_candidates(&nodes, threat, limit);
            let points: Vec<Point> =
                candidates.iter().map(|candidate| candidate.point).collect();
            let mut visibility = probe(threat, eye_height, &points).unwrap_or_default();
            visibility.resize(candidates.len(), None);
            candidates
                .into_iter()
                .zip(visibility)
                .map(|(candidate, visibility)| CoverEvidence {
                    candidate,
                    visibility,
                })
                .collect()
        });
        lua.create_userdata(Area {
            nodes,
            truncated,
            cover,
        })
        .map(Some)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use mlua::Scope;

    fn install<'s, 'env: 's>(
        scope: &'s Scope<'s, 'env>,
        mob: &Table,
        read: impl Fn(f32, &mut dyn FnMut(Point, f32)) -> Option<bool> + 's,
        probe: impl Fn([f64; 3], f32, &[[i32; 3]]) -> Option<Vec<Option<bool>>> + 's,
        eye_height: f32,
    ) -> Result<()> {
        let used = RefCell::new(false);
        mob.set("reachable_area", scope.create_function(move |lua, args| {
            reachable_area(Call { lua, args }, &used, &read, &probe, eye_height)
        })?)
    }
    #[test]
    fn cover_queries_are_bounded_and_keep_unknown_distinct() -> Result<()> {
        let lua = mlua::Lua::new();
        lua.sandbox(true)?;
        let mob = lua.create_table()?;
        lua.globals().set("mob", mob.clone())?;
        lua.scope(|scope| {
            install(
                scope,
                &mob,
                |cost, visit| {
                    assert_eq!(cost, 8.);
                    visit([0, 64, 0], 0.);
                    for x in 1..=12 {
                        visit([x, 64, 0], x as f32);
                    }
                    Some(false)
                },
                |threat, eye_height, candidates| {
                    assert_eq!(threat, [20., 64., 0.]);
                    assert_eq!(eye_height, 1.2);
                    assert!(candidates.len() <= 8);
                    Some(
                        candidates
                            .iter()
                            .enumerate()
                            .map(|(index, _)| match index % 3 {
                                0 => Some(true),
                                1 => Some(false),
                                _ => None,
                            })
                            .collect(),
                    )
                },
                1.2,
            )?;
            lua.load(
                r#"
                local area = mob:reachable_area(8, {
                    cover_from = vector.create(20, 64, 0),
                    cover_limit = 8,
                })
                local cover = area:cover()
                assert(cover and #cover == 8)
                local saw_cover, saw_visible, saw_unknown = false, false, false
                for _, candidate in ipairs(cover) do
                    assert(candidate.position and candidate.cost)
                    assert(candidate.distance and candidate.progress)
                    assert(candidate.cover ~= candidate.visible or candidate.unknown)
                    saw_cover = saw_cover or candidate.cover
                    saw_visible = saw_visible or candidate.visible
                    saw_unknown = saw_unknown or candidate.unknown
                end
                assert(saw_cover and saw_visible and saw_unknown)
                "#,
            )
            .exec()
        })?;
        lua.scope(|scope| {
            install(scope, &mob, |_, _| Some(false), |_, _, _| None, 1.2)?;
            lua.load("assert(mob:reachable_area(6):cover() == nil)")
                .exec()
        })?;
        lua.scope(|scope| {
            install(scope, &mob, |_, _| Some(false), |_, _, _| None, 1.2)?;
            lua.load(
                r#"
                assert(not pcall(function()
                    mob:reachable_area(6, {cover_from = vector.create(1, 2, 3), cover_limit = 17})
                end))
                "#,
            )
            .exec()
        })
    }
}
