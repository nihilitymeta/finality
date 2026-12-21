//! Parser and matcher bridging `modkit` command specs (`<arg:word>`, `<arg:number>`, `[opt:word]`)
//! to Horizon's native `mod_api::Command` and `CommandInvocation`.

use mod_api::{Command, CommandArgumentValue, CommandInvocation};

/// One parsed `M:command(spec, perm_level, handler)` registration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandSpec {
    /// The unit (see `reload.rs`) that registered it.
    pub mod_id: String,
    pub usage: String,
    pub literals: Vec<String>,
    pub perm_level: u8,
}

impl CommandSpec {
    /// Parses a usage string such as `"finality spawn <kind:word> [count:number]"`.
    pub fn parse(mod_id: &str, usage: &str, perm_level: u8) -> Result<Self, String> {
        let trimmed = usage.trim();
        if trimmed.is_empty() {
            return Err("command spec must not be empty".to_owned());
        }
        let mut literals = Vec::new();
        let mut seen_arg = false;
        let mut seen_optional = false;
        for token in trimmed.split_whitespace() {
            if let Some(inner) = token.strip_prefix('<').and_then(|s| s.strip_suffix('>')) {
                if seen_optional {
                    return Err(format!(
                        "required argument {token} cannot follow an optional argument in {usage:?}"
                    ));
                }
                validate_arg_token(inner, token)?;
                seen_arg = true;
            } else if let Some(inner) = token.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                validate_arg_token(inner, token)?;
                seen_arg = true;
                seen_optional = true;
            } else {
                if seen_arg {
                    return Err(format!(
                        "literal {token:?} cannot follow an argument in {usage:?}"
                    ));
                }
                literals.push(token.to_owned());
            }
        }
        if literals.is_empty() {
            return Err(format!("command spec {usage:?} has no root literal"));
        }
        Ok(Self {
            mod_id: mod_id.to_owned(),
            usage: trimmed.to_owned(),
            literals,
            perm_level: perm_level.min(4),
        })
    }

    pub fn to_horizon_command(&self) -> Command {
        Command::op(&self.usage, self.perm_level)
    }

    /// Returns true if a parsed `CommandInvocation` matches this spec's literal prefix.
    pub fn matches(&self, invocation: &CommandInvocation) -> bool {
        invocation.literals == self.literals
    }
}

fn validate_arg_token(inner: &str, raw: &str) -> Result<(), String> {
    let Some((name, kind)) = inner.split_once(':') else {
        return Err(format!("argument {raw} must have form <name:kind> or [name:kind]"));
    };
    if name.is_empty() || kind.is_empty() {
        return Err(format!("argument {raw} has empty name or kind"));
    }
    Ok(())
}

/// Converts a `CommandInvocation`'s arguments into a Luau table keyed by argument name.
pub fn invocation_args_to_lua(
    lua: &mlua::Lua,
    invocation: &CommandInvocation,
) -> mlua::Result<mlua::Table> {
    let table = lua.create_table_with_capacity(0, invocation.arguments.len())?;
    for arg in &invocation.arguments {
        let value = match &arg.value {
            CommandArgumentValue::String(s) => {
                mlua::Value::String(lua.create_string(s)?)
            }
            CommandArgumentValue::Integer(i) => mlua::Value::Integer(*i as mlua::Integer),
            CommandArgumentValue::Long(l) => mlua::Value::Integer(*l as mlua::Integer),
            CommandArgumentValue::Number(n) => mlua::Value::Number(*n),
            CommandArgumentValue::Boolean(b) => mlua::Value::Boolean(*b),
            CommandArgumentValue::Vec3(v) => {
                mlua::Value::Vector(mlua::Vector::new(v[0] as f32, v[1] as f32, v[2] as f32))
            }
            CommandArgumentValue::BlockPos(p) => {
                mlua::Value::Vector(mlua::Vector::new(p[0] as f32, p[1] as f32, p[2] as f32))
            }
            CommandArgumentValue::Vec2(v) => {
                mlua::Value::Vector(mlua::Vector::new(v[0] as f32, v[1] as f32, 0.0))
            }
            CommandArgumentValue::Id(id) => {
                mlua::Value::String(lua.create_string(id.to_string())?)
            }
            CommandArgumentValue::Player(p) => mlua::Value::Integer(p.entity().id() as mlua::Integer),
            CommandArgumentValue::Entity(e) => mlua::Value::Integer(e.id() as mlua::Integer),
            other => mlua::Value::String(lua.create_string(format!("{other:?}"))?),
        };
        table.set(arg.name.as_str(), value)?;
    }
    Ok(table)
}
