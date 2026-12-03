fn main() -> Result<(), Box<dyn std::error::Error>> {
    tonic_prost_build::configure()
        .build_server(false)
        .compile_protos(
            &["../../proto/invocation/v0/invocation.proto"],
            &["../../proto/invocation/v0/"],
        )?;
    Ok(())
}
