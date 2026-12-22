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
    // A separate output directory prevents imported extern packages from
    // overwriting the invocation messages generated above. Only the worker
    // protocol needs native server generation; WASM retains message/client code.
    let worker_out = std::path::PathBuf::from(std::env::var("OUT_DIR")?).join("worker");
    std::fs::create_dir_all(&worker_out)?;
    tonic_prost_build::configure()
        .out_dir(worker_out)
        .build_server(std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() != Ok("wasm32"))
        .build_transport(std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() != Ok("wasm32"))
        .extern_path(".noctiforge.invocation.v0", "crate::invocation")
        .compile_protos(&["../../proto/worker/v0/worker.proto"], &["../../proto"])?;
    let scheduler_out = std::path::PathBuf::from(std::env::var("OUT_DIR")?).join("scheduler");
    std::fs::create_dir_all(&scheduler_out)?;
    tonic_prost_build::configure()
        .out_dir(scheduler_out)
        .build_server(std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() != Ok("wasm32"))
        .build_transport(std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() != Ok("wasm32"))
        .extern_path(".noctiforge.invocation.v0", "crate::invocation")
        .compile_protos(
            &["../../proto/scheduler/v0/scheduler.proto"],
            &["../../proto"],
        )?;
    Ok(())
}
