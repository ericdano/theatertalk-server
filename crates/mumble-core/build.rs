// Compiles the Mumble protobuf definitions with protox (a pure-Rust protobuf
// compiler), so building never needs a system `protoc`, which matters when
// cross-compiling for iOS and Android.
fn main() {
    let proto_dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../proto");
    let files = [
        format!("{proto_dir}/Mumble.proto"),
        format!("{proto_dir}/MumbleUDP.proto"),
    ];
    for f in &files {
        println!("cargo:rerun-if-changed={f}");
    }
    let fds = protox::compile(&files, [proto_dir]).expect("failed to parse Mumble .proto files");
    prost_build::Config::new()
        .compile_fds(fds)
        .expect("failed to generate Rust code from Mumble .proto files");
}
