//! Generates the Cursor client protocol and the internal localmock/inference
//! bindings. Each source set gets its own OUT_DIR subtree and descriptor so
//! packages with the same name never overwrite each other.
use std::path::{Path, PathBuf};

const CURSOR_PROTO_DIR: &str = "../protocols/cursor";
const INTERNAL_PROTO_DIR: &str = "proto";
const AGENT_EXTERN_PATH: &str = "crate::cursor::protocol::proto::agent::v1";

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("manifest directory"));
    let cursor_dir = manifest.join(CURSOR_PROTO_DIR);
    let internal_dir = manifest.join(INTERNAL_PROTO_DIR);
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("build output directory"));

    generate(
        &[
            cursor_dir.join("agent_v1.proto"),
            cursor_dir.join("aiserver_v1.proto"),
        ],
        std::slice::from_ref(&cursor_dir),
        &out.join("cursor"),
        &[],
    );
    generate(
        &[
            internal_dir.join("localmock_agent.proto"),
            internal_dir.join("localmock_aiserver.proto"),
        ],
        std::slice::from_ref(&internal_dir),
        &out.join("localmock"),
        &[],
    );
    generate(
        &[internal_dir.join("local_loop_inference.proto")],
        &[internal_dir, cursor_dir],
        &out.join("inference"),
        &[(".agent.v1", AGENT_EXTERN_PATH)],
    );
}

fn generate(files: &[PathBuf], includes: &[PathBuf], output: &Path, extern_paths: &[(&str, &str)]) {
    std::fs::create_dir_all(output).expect("create generated module directory");
    let mut config = prost_build::Config::new();
    config
        .out_dir(output)
        .protoc_executable(protoc_bin_vendored::protoc_bin_path().expect("vendored protoc"))
        .file_descriptor_set_path(output.join("cursor_protocol_descriptors.bin"));
    for (proto_path, rust_path) in extern_paths {
        config.extern_path(*proto_path, *rust_path);
    }
    for file in files {
        println!("cargo:rerun-if-changed={}", file.display());
    }
    let includes = includes
        .iter()
        .cloned()
        .chain(std::iter::once(
            protoc_bin_vendored::include_path().expect("vendored protobuf includes"),
        ))
        .collect::<Vec<_>>();
    config
        .compile_protos(files, &includes)
        .unwrap_or_else(|error| panic!("generate {}: {error}", output.display()));
}
