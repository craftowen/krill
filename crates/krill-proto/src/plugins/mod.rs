//! Community plugin contracts: manifest v2, deterministic SHA-256 tree hashing,
//! consent fingerprinting, and daemon/client IPC RPC DTOs (Issue #421, Option B:
//! Tier 0 `data` + Tier 1 `declarative`).

pub mod consent;
pub mod hash;
pub mod manifest;
pub mod rpc;

use std::path::{Path, PathBuf};

/// IPC frame kind: client -> daemon plugin RPC (`EXT_FEAT_PLUGINS` required).
pub const PLUGIN_REQ: u8 = 0x49;
/// IPC frame kind: daemon -> client plugin RPC reply (`EXT_FEAT_PLUGINS` required).
pub const PLUGIN_REPLY: u8 = 0x69;

/// Canonical directory storing installed plugin versions and `plugins.lock.json`.
#[must_use]
pub fn plugins_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("plugins")
}

/// Canonical directory storing plugin runtime metadata, audit log, and state.
#[must_use]
pub fn plugins_data_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("plugins-data")
}

/// Lockfile recording installed plugins, sources, content hashes, and consent state.
#[must_use]
pub fn plugins_lockfile_path(state_dir: &Path) -> PathBuf {
    plugins_dir(state_dir).join("plugins.lock.json")
}

/// Single-file stamp updated whenever plugin state changes so clients can watch
/// one `stat(2)` without scanning directories during idle polling.
#[must_use]
pub fn plugins_registry_stamp_path(state_dir: &Path) -> PathBuf {
    plugins_dir(state_dir).join("registry.json")
}

/// Rotating JSONL audit log for plugin installations, approvals, and state mutations.
#[must_use]
pub fn plugins_audit_log_path(state_dir: &Path) -> PathBuf {
    plugins_data_dir(state_dir).join("audit.log")
}

/// Encode a [`rpc::PluginRpcRequest`] frame (`PLUGIN_REQ = 0x49`).
pub fn encode_request(req: &rpc::PluginRpcRequest) -> Result<Vec<u8>, crate::ipc::Error> {
    crate::ipc::encode(PLUGIN_REQ, req)
}

/// Decode a [`rpc::PluginRpcRequest`] frame.
pub fn decode_request(kind: u8, body: &[u8]) -> Result<rpc::PluginRpcRequest, crate::ipc::Error> {
    crate::ipc::decode(PLUGIN_REQ, kind, body)
}

/// Encode a [`rpc::PluginRpcReply`] frame (`PLUGIN_REPLY = 0x69`).
pub fn encode_reply(reply: &rpc::PluginRpcReply) -> Result<Vec<u8>, crate::ipc::Error> {
    crate::ipc::encode(PLUGIN_REPLY, reply)
}

/// Decode a [`rpc::PluginRpcReply`] frame.
pub fn decode_reply(kind: u8, body: &[u8]) -> Result<rpc::PluginRpcReply, crate::ipc::Error> {
    crate::ipc::decode(PLUGIN_REPLY, kind, body)
}
