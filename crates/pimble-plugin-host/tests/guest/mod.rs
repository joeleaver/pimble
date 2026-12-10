//! Hand-written guests for the desktop engine's tests: WAT modules that
//! describe themselves with a given manifest (wasmtime reads WAT text).

use pimble_plugin_abi::{encode, Manifest, Op, Provision, SourceShape, ViewerDecl};

pub fn manifest(abi: u32, viewer: &str) -> Manifest {
    Manifest {
        id: format!("{viewer}-test"),
        name: format!("{viewer} test"),
        version: "0.0.1".into(),
        abi,
        rinch: "test".into(),
        provides: vec![Provision::Viewer(ViewerDecl { id: viewer.into(), name: viewer.into(), takes: vec![SourceShape::Any] })],
        asks: Default::default(),
    }
}

/// A WAT data string holding `bytes`.
fn data(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("\\{b:02x}")).collect()
}

/// A hand-written guest: it describes itself as `manifest`, and its mount runs
/// `mount_body` (WAT instructions), with `ops` at address 4096 for it to flush.
pub fn guest(manifest: &Manifest, mount_body: &str, ops: &[Op]) -> Vec<u8> {
    let described = encode(manifest);
    let ops = encode(&ops.to_vec());
    let packed = (1024u64 << 32) | described.len() as u64;
    let wat = format!(
        r#"(module
  (import "pimble" "pimble_flush" (func $flush (param i32 i32)))
  (memory (export "memory") 1)
  (data (i32.const 1024) "{described}")
  (data (i32.const 4096) "{ops_data}")
  (global $bump (mut i32) (i32.const 16384))
  (func (export "pimble_alloc") (param $len i32) (result i32) (local $p i32)
    global.get $bump local.set $p
    global.get $bump local.get $len i32.add global.set $bump
    local.get $p)
  (func (export "pimble_free") (param i32 i32))
  (func (export "pimble_describe") (result i64) i64.const {packed})
  (func (export "pimble_mount") (param i32 i32) {mount_body})
  (func (export "pimble_dispatch") (param i32 i32) (result i32) i32.const 0)
  (func (export "pimble_props_changed") (param i32 i32))
  (func (export "pimble_unmount"))
  (func (export "pimble_fire_timeout") (param i64))
  (func (export "pimble_poll_task") (param i64))
  (func (export "pimble_drain_polls") (result i64) i64.const -1)
  (func (export "pimble_resolve") (param i32 i32))
  (func (export "pimble_host_state") (param i32 i32))
  (func (export "pimble_drag_ended"))
)"#,
        described = data(&described),
        ops_data = data(&ops),
        mount_body = mount_body.replace("OPS_LEN", &ops.len().to_string()),
    );
    wat.into_bytes()
}

