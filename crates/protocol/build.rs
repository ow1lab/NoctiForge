fn main() -> Result<(), Box<dyn std::error::Error>> {
    tonic_prost_build::configure()
        .build_server(false)
        .build_transport(std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() != Ok("wasm32"))
        .compile_protos(
            &[
                "../../proto/invocation/v0/invocation.proto",
                "../../proto/artifact/v0/artifact.proto",
            ],
            &["../../proto"],
        )?;
    Ok(())
}
