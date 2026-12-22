//! Deliberately fixed, read-only developer fixture; not a programmable computer.
use horizon_core::nbt::{Compound, Tag};
use mod_api::{AttachmentCodec, AttachmentError, AttachmentType, BlockEntityPart,
    BlockEntityPartState, BlockEntityTickEvent, BlockEntityTicksEvent, BlockPart,
    BlocksEvent, Host, Registrar, ServerHost};

// A selector, not a host path or arbitrary volume ID. Only value 1 is accepted.
static VOLUME: AttachmentType<i32> = AttachmentType {
    namespace: "finality_lua", name: "dev_computer_volume", default: || 1,
    codec: Some(AttachmentCodec {
        encode: |n| Ok([("volume".into(), Tag::Int(*n))].into()),
        decode: |saved: &Compound| match saved.get(&"volume".into()) {
            Some(Tag::Int(1)) => Ok(1),
            _ => Err(AttachmentError::Decode),
        },
    }), copy_on_death: false, sync: false,
};

struct Computer;
#[mod_api::horizon_part]
impl BlockPart for Computer {}
#[mod_api::horizon_part]
impl BlockEntityPart for Computer {
    fn block_entity_ticks(&self, _: &dyn Host, event: &mut BlockEntityTicksEvent<'_>) {
        event.ticks = true;
    }
    fn block_entity_tick(&self, host: &mut dyn ServerHost, event: &mut BlockEntityTickEvent<'_>) {
        let Some(level) = host.level(host.dimension()) else { return };
        let Some(entity) = host.block_entity_identity(level, event.pos) else { return };
        if !event.entity.data.is_empty() { return; }
        let mut selector = 0;
        if let Err(error) = Computer::edit_state(host, entity, |_, volume| selector = *volume) {
            log::warn!("[dev computer] attachment: {error:?}");
            return;
        }
        if selector != 1 { log::warn!("[dev computer] invalid volume selector"); return; }
        let fs = known_volume();
        match fs.read("/hello.txt") {
            Ok(bytes) => {
                log::info!("[dev computer] {:?}: /hello.txt = {:?}", event.pos, String::from_utf8_lossy(bytes));
                event.entity.data.push(1);
            }
            Err(error) => log::warn!("[dev computer] fixed volume: {error:?}"),
        }
    }
}
impl BlockEntityPartState for Computer {
    type Data = i32;
    const DATA: &'static AttachmentType<i32> = &VOLUME;
}
fn known_volume() -> finality_vfs::Filesystem {
    let mut fs = finality_vfs::Filesystem::new();
    fs.write("/hello.txt", b"Finality fixture\n").expect("fixed volume fits");
    fs
}
pub(crate) fn register(r: &mut dyn Registrar) {
    let kind = r.block_entity_type("dev_computer").blocks(&["finality_lua:dev_computer"]).build();
    r.block_entity_part_with_state(&kind, Computer).expect("dev computer registration");
}
pub(crate) fn blocks(event: &mut BlocksEvent<'_>) {
    event.blocks.push(mod_api::Block::new("finality_lua:dev_computer", "minecraft:stone"));
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fixed_volume_and_selector() {
        assert_eq!(known_volume().read("/hello.txt"), Ok(&b"Finality fixture\n"[..]));
        let codec = VOLUME.codec.as_ref().unwrap();
        assert!((codec.decode)(&[("volume".into(), Tag::Int(2))].into()).is_err());
    }
}
