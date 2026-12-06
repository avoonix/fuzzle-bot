use std::path::{Path, PathBuf};

use qdrant_edge::{
    Distance, EdgeConfigBuilder, EdgeShard, EdgeVectorParamsBuilder, PointId, PointInsertOperations, PointOperations, PointStructPersisted,
    UpdateOperation, VectorPersisted, VectorStructPersisted,
};
use search::{Collection, Edge};
use serde_json::Value;

fn old_edge_folder(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    for collection in Collection::ALL {
        let path = dir.join(collection.name());
        std::fs::create_dir_all(&path).unwrap();
        let shard = EdgeShard::new(&path, EdgeConfigBuilder::new().build()).unwrap();
        let point = PointStructPersisted { id: PointId::NumId(1), vector: VectorStructPersisted::Named(Default::default()), payload: None };
        shard.update(UpdateOperation::PointOperation(PointOperations::UpsertPoints(PointInsertOperations::PointsList(vec![point])))).unwrap();
    }
    dir
}

fn payload_storage(dir: &Path, collection: Collection) -> Vec<String> {
    std::fs::read_dir(dir.join(collection.name()).join("segments"))
        .unwrap()
        .map(|segment| {
            let state: Value = serde_json::from_slice(&std::fs::read(segment.unwrap().path().join("segment.json")).unwrap()).unwrap();
            state["config"]["payload_storage_type"]["type"].as_str().unwrap().to_owned()
        })
        .collect()
}
