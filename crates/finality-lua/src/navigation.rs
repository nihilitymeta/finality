//! Goal-only navigation reads. No world or mob references escape lua.scope.
use crate::runtime::vec3_to_lua;
use finality_nav::{MAX_COST, Point, Preferences, center};
use mlua::{Error, Result, Scope, Table, UserData, UserDataFields, UserDataMethods, Vector};

struct Area {
    nodes: Vec<(Point, f32)>,
    truncated: bool,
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

pub(crate) fn install<'s, 'env: 's>(
    scope: &'s Scope<'s, 'env>,
    mob: &Table,
    read: impl Fn(f32, &mut dyn FnMut(Point, f32)) -> Option<bool> + 's,
) -> Result<()> {
    let mut used = false;
    mob.set(
        "reachable_area",
        scope.create_function_mut(move |lua, (_, cost): (Table, f32)| {
            if !(0.0..=MAX_COST).contains(&cost) {
                return Err(Error::runtime("travel budget must be between 0 and 32"));
            }
            if used {
                return Err(Error::runtime(
                    "reuse the reachable area within this goal callback",
                ));
            }
            used = true;
            let mut nodes = Vec::new();
            let Some(truncated) = read(cost, &mut |p, c| nodes.push((p, c))) else {
                return Ok(None);
            };
            lua.create_userdata(Area { nodes, truncated }).map(Some)
        })?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn luau_queries_are_bounded_and_reusable() -> Result<()> {
        let lua = mlua::Lua::new();
        lua.sandbox(true)?;
        let mob = lua.create_table()?;
        lua.globals().set("mob", mob.clone())?;
        lua.scope(|scope| {
            install(scope, &mob, |cost, visit| {
                assert_eq!(cost, 6.);
                visit([-1, 64, 0], 0.);
                visit([-2, 64, 0], 1.);
                visit([-1, 65, 1], 1.5);
                Some(true)
            })?;
            lua.load(
                r#"
                assert(not pcall(function() mob:reachable_area(0/0) end))
                assert(not pcall(function() mob:reachable_area(33) end))
                local a = mob:reachable_area(6)
                assert(a.truncated and a.count == 3)
                local p = a:positions()
                assert(a:contains(p[1]) and a:cost(p[2]) == 1)
                assert(a:cost(vector.create(-1.75,65,0)) == nil)
                assert(a:best({toward=p[3]}) == p[3])
                assert(a:best({away=p[3]}) == p[2])
                assert(a:best({min_cost=2}) == nil)
                assert(a:choose_weighted(0) == p[2])
                assert(not pcall(function() a:choose_weighted(1) end))
                assert(not pcall(function() mob:reachable_area(6) end))
            "#,
            )
            .exec()
        })
    }
}
