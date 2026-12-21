//! Native nested NBT <-> serde_json::Value <-> mlua::Value state bridge backed by
//! Horizon's `EntityPartState` / `AttachmentType`.
//!
//! Replaces the old `finality_blob` + `loadstring` string-eval workaround with real
//! structured NBT inside each entity's attachment map.

use horizon_core::nbt::{Compound, JavaString, Tag};
use mod_api::{AttachmentCodec, AttachmentError, AttachmentType, Wire};
use serde_json::{Map, Value as JsonValue};

/// Persisted per-entity AI state.
///
/// Crosses the Horizon `Wire` boundary as canonical JSON text (opaque string) while
/// saving to chunk/entity NBT as true nested NBT compounds, lists, longs, doubles,
/// bytes (booleans), and strings.
#[derive(Clone, Debug, PartialEq, Eq, Wire)]
pub struct EntityAiState {
    pub json: String,
}

impl Default for EntityAiState {
    fn default() -> Self {
        Self {
            json: "{}".to_owned(),
        }
    }
}

impl EntityAiState {
    pub fn from_map(map: Map<String, JsonValue>) -> Self {
        let json =
            serde_json::to_string(&JsonValue::Object(map)).unwrap_or_else(|_| "{}".to_owned());
        Self { json }
    }

    pub fn to_map(&self) -> Map<String, JsonValue> {
        match serde_json::from_str::<JsonValue>(&self.json) {
            Ok(JsonValue::Object(map)) => map,
            _ => Map::new(),
        }
    }

    pub fn encode_nbt(&self) -> Result<Compound, AttachmentError> {
        let map = self.to_map();
        let mut compound = Compound::default();
        for (k, v) in map {
            if let Some(tag) = json_to_nbt(&v) {
                compound.insert(JavaString::from(k.as_str()), tag);
            }
        }
        Ok(compound)
    }

    pub fn decode_nbt(compound: &Compound) -> Result<Self, AttachmentError> {
        let mut map = Map::new();
        for (k, v) in compound.iter() {
            if let Ok(key) = k.to_string() {
                map.insert(key, nbt_to_json(v));
            }
        }
        Ok(Self::from_map(map))
    }
}

fn encode_state(value: &EntityAiState) -> Result<Compound, AttachmentError> {
    value.encode_nbt()
}

fn decode_state(saved: &Compound) -> Result<EntityAiState, AttachmentError> {
    EntityAiState::decode_nbt(saved)
}

/// Process-wide attachment type storing per-mob Luau state (`finality_lua:state`).
pub static AI_STATE_ATTACHMENT: AttachmentType<EntityAiState> = AttachmentType {
    namespace: "finality_lua",
    name: "state",
    default: EntityAiState::default,
    codec: Some(AttachmentCodec {
        encode: encode_state,
        decode: decode_state,
    }),
    copy_on_death: false,
    sync: false,
};

/// Converts a `serde_json::Value` into a native `horizon_core::nbt::Tag`.
///
/// Encoding rules (lossless for every JSON/Luau primitive):
/// - `Bool(b)` -> `Tag::Byte(1 | 0)`
/// - `Number` (int) -> `Tag::Long(i64)` (integers never use `Byte`)
/// - `Number` (float) -> `Tag::Double(f.to_bits())`
/// - `String(s)` -> `Tag::String(JavaString)`
/// - `Array(arr)` -> `Tag::List(...)` (null elements skipped)
/// - `Object(obj)` -> `Tag::Compound(...)` (null values omitted)
/// - `Null` -> `None`
pub fn json_to_nbt(value: &JsonValue) -> Option<Tag> {
    match value {
        JsonValue::Null => None,
        JsonValue::Bool(b) => Some(Tag::Byte(if *b { 1 } else { 0 })),
        JsonValue::Number(n) => {
            if let Some(i) = n.as_i64() {
                Some(Tag::Long(i))
            } else if let Some(u) = n.as_u64() {
                Some(Tag::Long(u as i64))
            } else {
                n.as_f64().map(|f| Tag::Double(f.to_bits()))
            }
        }
        JsonValue::String(s) => Some(Tag::String(JavaString::from(s.as_str()))),
        JsonValue::Array(items) => {
            let list = items.iter().filter_map(json_to_nbt).collect();
            Some(Tag::List(list))
        }
        JsonValue::Object(obj) => {
            let mut compound = Compound::default();
            for (k, v) in obj {
                if let Some(tag) = json_to_nbt(v) {
                    compound.insert(JavaString::from(k.as_str()), tag);
                }
            }
            Some(Tag::Compound(compound))
        }
    }
}

/// Converts a native `horizon_core::nbt::Tag` back into a `serde_json::Value`.
pub fn nbt_to_json(tag: &Tag) -> JsonValue {
    match tag {
        Tag::End => JsonValue::Null,
        Tag::Byte(b) => JsonValue::Bool(*b != 0),
        Tag::Short(s) => JsonValue::from(*s),
        Tag::Int(i) => JsonValue::from(*i),
        Tag::Long(l) => JsonValue::from(*l),
        Tag::Float(bits) => {
            let f = f32::from_bits(*bits) as f64;
            serde_json::Number::from_f64(f)
                .map(JsonValue::Number)
                .unwrap_or(JsonValue::Null)
        }
        Tag::Double(bits) => {
            let f = f64::from_bits(*bits);
            serde_json::Number::from_f64(f)
                .map(JsonValue::Number)
                .unwrap_or(JsonValue::Null)
        }
        Tag::ByteArray(bytes) => {
            JsonValue::Array(bytes.iter().map(|b| JsonValue::from(*b)).collect())
        }
        Tag::String(s) => JsonValue::String(s.to_string().unwrap_or_default()),
        Tag::List(items) => JsonValue::Array(items.iter().map(nbt_to_json).collect()),
        Tag::Compound(compound) => {
            let mut map = Map::new();
            for (k, v) in compound.iter() {
                if let Ok(key) = k.to_string() {
                    map.insert(key, nbt_to_json(v));
                }
            }
            JsonValue::Object(map)
        }
        Tag::IntArray(ints) => JsonValue::Array(ints.iter().map(|i| JsonValue::from(*i)).collect()),
        Tag::LongArray(longs) => {
            JsonValue::Array(longs.iter().map(|l| JsonValue::from(*l)).collect())
        }
    }
}

/// Lossily converts a Luau value into JSON, stripping non-serializable values
/// (functions, threads, userdata) instead of failing a save.
/// Native Luau `vector` values serialize as `{ x, y, z }` objects.
pub fn lua_value_to_json(value: &mlua::Value) -> Option<JsonValue> {
    lua_value_to_json_depth(value, 0)
}

const MAX_STATE_DEPTH: usize = 32;

fn lua_value_to_json_depth(value: &mlua::Value, depth: usize) -> Option<JsonValue> {
    if depth > MAX_STATE_DEPTH {
        return None;
    }
    match value {
        mlua::Value::Nil => None,
        mlua::Value::Boolean(b) => Some(JsonValue::Bool(*b)),
        mlua::Value::Integer(i) => Some(JsonValue::from(*i)),
        mlua::Value::Number(n) => {
            if !n.is_finite() {
                return None;
            }
            serde_json::Number::from_f64(*n).map(JsonValue::Number)
        }
        mlua::Value::Vector(v) => {
            let (x, y, z) = (v.x() as f64, v.y() as f64, v.z() as f64);
            if !(x.is_finite() && y.is_finite() && z.is_finite()) {
                return None;
            }
            let mut map = Map::new();
            map.insert("x".to_owned(), JsonValue::from(x));
            map.insert("y".to_owned(), JsonValue::from(y));
            map.insert("z".to_owned(), JsonValue::from(z));
            Some(JsonValue::Object(map))
        }
        mlua::Value::String(s) => s.to_str().ok().map(|s| JsonValue::String(s.to_owned())),
        mlua::Value::Table(t) => {
            // Detect dense 1-based array tables (matching Luau/JSON conventions).
            let mut max_index = 0usize;
            let mut int_count = 0usize;
            let mut has_non_array = false;
            for pair in t.pairs::<mlua::Value, mlua::Value>() {
                let Ok((k, v)) = pair else { continue };
                if matches!(
                    v,
                    mlua::Value::Function(_)
                        | mlua::Value::Thread(_)
                        | mlua::Value::UserData(_)
                        | mlua::Value::LightUserData(_)
                        | mlua::Value::Error(_)
                ) {
                    continue;
                }
                match k {
                    mlua::Value::Integer(i) if i >= 1 => {
                        let idx = i as usize;
                        max_index = max_index.max(idx);
                        int_count += 1;
                    }
                    mlua::Value::Number(f) if f >= 1.0 && f.fract() == 0.0 => {
                        let idx = f as usize;
                        max_index = max_index.max(idx);
                        int_count += 1;
                    }
                    _ => {
                        has_non_array = true;
                    }
                }
            }

            if !has_non_array && int_count > 0 && max_index == int_count {
                let mut arr = Vec::with_capacity(max_index);
                for i in 1..=max_index {
                    if let Ok(v) = t.get::<mlua::Value>(i) {
                        if let Some(jv) = lua_value_to_json_depth(&v, depth + 1) {
                            arr.push(jv);
                        }
                    }
                }
                Some(JsonValue::Array(arr))
            } else {
                let mut map = Map::new();
                for pair in t.pairs::<mlua::Value, mlua::Value>() {
                    let Ok((k, v)) = pair else { continue };
                    let key = match k {
                        mlua::Value::String(s) => match s.to_str() {
                            Ok(s) => s.to_owned(),
                            Err(_) => continue,
                        },
                        mlua::Value::Integer(i) => i.to_string(),
                        mlua::Value::Number(f) if f.is_finite() => f.to_string(),
                        _ => continue,
                    };
                    if let Some(jv) = lua_value_to_json_depth(&v, depth + 1) {
                        map.insert(key, jv);
                    }
                }
                Some(JsonValue::Object(map))
            }
        }
        mlua::Value::Function(_)
        | mlua::Value::Thread(_)
        | mlua::Value::UserData(_)
        | mlua::Value::LightUserData(_)
        | mlua::Value::Error(_)
        | mlua::Value::Buffer(_)
        | mlua::Value::Other(_) => None,
    }
}

/// Converts a `serde_json::Value` into a Luau value.
pub fn json_to_lua_value(lua: &mlua::Lua, value: &JsonValue) -> mlua::Result<mlua::Value> {
    match value {
        JsonValue::Null => Ok(mlua::Value::Nil),
        JsonValue::Bool(b) => Ok(mlua::Value::Boolean(*b)),
        JsonValue::Number(n) => {
            if let Some(i) = n.as_i64() {
                Ok(mlua::Value::Integer(i as mlua::Integer))
            } else {
                Ok(mlua::Value::Number(n.as_f64().unwrap_or(0.0)))
            }
        }
        JsonValue::String(s) => Ok(mlua::Value::String(lua.create_string(s)?)),
        JsonValue::Array(items) => {
            let table = lua.create_table_with_capacity(items.len(), 0)?;
            for (i, item) in items.iter().enumerate() {
                table.set(i + 1, json_to_lua_value(lua, item)?)?;
            }
            Ok(mlua::Value::Table(table))
        }
        JsonValue::Object(obj) => {
            let table = lua.create_table_with_capacity(0, obj.len())?;
            for (k, v) in obj {
                table.set(k.as_str(), json_to_lua_value(lua, v)?)?;
            }
            Ok(mlua::Value::Table(table))
        }
    }
}

/// Converts a Luau table into an `EntityAiState`, stripping non-serializable entries.
pub fn lua_table_to_state(table: &mlua::Table) -> EntityAiState {
    match lua_value_to_json(&mlua::Value::Table(table.clone())) {
        Some(JsonValue::Object(map)) => EntityAiState::from_map(map),
        _ => EntityAiState::default(),
    }
}

/// Converts an `EntityAiState` into a fresh Luau table.
pub fn state_to_lua_table(lua: &mlua::Lua, state: &EntityAiState) -> mlua::Result<mlua::Table> {
    let map = state.to_map();
    let table = lua.create_table_with_capacity(0, map.len())?;
    for (k, v) in map {
        table.set(k.as_str(), json_to_lua_value(lua, &v)?)?;
    }
    Ok(table)
}
