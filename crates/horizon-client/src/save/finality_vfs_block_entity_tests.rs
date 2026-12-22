//! Developer fixture only: no registered block, gameplay integration or server lifecycle.
//! Uses the actual mod block-entity NBT codec and an Anvil region file, but a
//! synthetic chunk record. This does not establish live-server crash durability.
use super::*;
use crate::containers::{BlockEntity, ModBlockEntity, ModBlockEntityFields};
use finality_vfs::{Error, Filesystem};
use horizon_core::nbt::Limits;
use horizon_world::{
    compression::Compression,
    region::{ChunkRecord, RegionFile},
};

const KEY: &str = "finality:test_vfs";
const KIND: &str = "test:vfs_fixture";

type Pos = (i32, i32, i32);

fn entity(fs: &Filesystem) -> BlockEntity {
    let mut fields = ModBlockEntityFields::default();
    fields.nbt.insert(KEY.into(), Tag::ByteArray(fs.snapshot()));
    BlockEntity::Mod(Box::new(ModBlockEntity::new(KIND.into(), fields)))
}

fn load(tag: &Tag) -> (Pos, std::result::Result<Filesystem, Error>) {
    let (pos, entity) = decode_block_entity(tag).expect("mod block entity");
    let BlockEntity::Mod(entity) = entity else {
        panic!("not a mod block entity")
    };
    assert_eq!(entity.id(), KIND);
    let Some(Tag::ByteArray(bytes)) = entity.nbt.get(&KEY.into()) else {
        panic!("missing byte snapshot")
    };
    (pos, Filesystem::from_snapshot(bytes))
}

#[test]
fn vfs_snapshots_survive_block_entity_nbt_region_reopen() {
    let mut first = Filesystem::new();
    first.write("/hello", &[0, 255, 7, 0]).unwrap();
    let mut second = Filesystem::new();
    second.write("/hello", b"other computer").unwrap();
    second.write("/only-second", b"isolation").unwrap();
    let positions = [(2, 64, 3), (7, 64, 3)];
    let tags = vec![
        block_entity_encode::encode(positions[0], &entity(&first), KIND),
        block_entity_encode::encode(positions[1], &entity(&second), KIND),
    ];
    let root = NamedTag {
        name: "".into(),
        tag: Tag::compound([("block_entities", Tag::List(tags))]),
    };
    let record = ChunkRecord::from_nbt(&root, Compression::Zlib, 0, Limits::saved()).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("r.0.0.mca");
    let chunk = ChunkPos::new(0, 0);
    {
        let mut region = RegionFile::open_writable(&path, true).unwrap();
        region.write(chunk, &record).unwrap();
        region.sync().unwrap();
    }
    let mut region = RegionFile::open(&path).unwrap();
    let saved = region.read_nbt(chunk).unwrap().unwrap();
    let Some(Tag::List(tags)) = saved.tag.get("block_entities") else {
        panic!("missing entities")
    };
    assert_eq!(tags.len(), 2);
    let (pos_a, a) = load(&tags[0]);
    let (pos_b, b) = load(&tags[1]);
    assert_eq!((pos_a, pos_b), (positions[0], positions[1]));
    let mut a = a.unwrap();
    let b = b.unwrap();
    assert_eq!(a.read("/hello").unwrap(), &[0, 255, 7, 0]);
    assert_eq!(a.read("/only-second"), Err(Error::NotFound));
    assert_eq!(b.read("/hello").unwrap(), b"other computer");
    a.write("/hello", b"changed").unwrap();
    assert_eq!(b.read("/hello").unwrap(), b"other computer");
    assert_eq!(
        load(&block_entity_encode::encode(pos_a, &entity(&a), KIND))
            .1
            .unwrap(),
        a
    );

    // A future snapshot version and damaged data must not become an empty disk.
    for (bytes, expected) in [
        (b"FVFS\x02\x00\x00\x00".to_vec(), Error::UnsupportedVersion),
        (b"broken".to_vec(), Error::InvalidSnapshot),
    ] {
        let mut fields = ModBlockEntityFields::default();
        fields.nbt.insert(KEY.into(), Tag::ByteArray(bytes));
        let bad = BlockEntity::Mod(Box::new(ModBlockEntity::new(KIND.into(), fields)));
        assert_eq!(
            load(&block_entity_encode::encode(pos_a, &bad, KIND)).1,
            Err(expected)
        );
    }
}
