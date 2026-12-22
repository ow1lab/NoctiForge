fn main() -> Result<(), Box<dyn std::error::Error>> {
    tonic_prost_build::configure()
        .build_client(false)
        .compile_protos(
            &["../../proto/artifact/v0/artifact.proto"],
            &["../../proto/artifact"],
        )?;
    Ok(())
}
