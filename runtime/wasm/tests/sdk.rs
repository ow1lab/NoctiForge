//! Opt-in end-to-end test against the Rust SDK's compiled examples/echo artifact.
use noctiforge_protocol::invocation::invoke_response::Result as InvocationResult;
use runtime_core::{Context, ExecutionLimits, InvokeRequest, Runtime, RuntimeConfig};
use runtime_wasm::WasmEngine;

#[tokio::test]
#[ignore = "requires NOCTIFORGE_SDK_WASM pointing to the SDK's compiled echo.wasm"]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
async fn invokes_rust_sdk_echo() {
    let path = std::env::var("NOCTIFORGE_SDK_WASM").expect("set NOCTIFORGE_SDK_WASM");
    let artifact = std::fs::read(path).expect("read SDK Wasm artifact").into();
    let mut instance = WasmEngine::default()
        .start(RuntimeConfig {
            artifact,
            limits: ExecutionLimits::default(),
        })
        .await
        .unwrap();
    for (payload, context, expected) in [
        (
            br#"{"name":"NoctiForge"}"#.as_slice(),
            true,
            Ok(br#"{"msg":"Hello NoctiForge"}"#.as_slice()),
        ),
        (
            br#"{"name":""}"#.as_slice(),
            true,
            Err("echo/empty_message"),
        ),
        (b"invalid JSON".as_slice(), true, Err("sdk/invalid_request")),
        (
            br#"{"name":"NoctiForge"}"#.as_slice(),
            false,
            Err("sdk/missing_context"),
        ),
        (
            br#"{"name":"again"}"#.as_slice(),
            true,
            Ok(br#"{"msg":"Hello again"}"#.as_slice()),
        ),
    ] {
        let response = instance
            .invoke(InvokeRequest {
                payload: payload.to_vec(),
                context: context.then(|| Context {
                    invocation_id: "sdk-integration-test".into(),
                    ..Context::default()
                }),
            })
            .await
            .unwrap();
        match (response.result, expected) {
            (Some(InvocationResult::Output(output)), Ok(expected)) => assert_eq!(output, expected),
            (Some(InvocationResult::Problem(problem)), Err(expected)) => {
                assert_eq!(problem.r#type, expected);
            }
            (actual, expected) => panic!("expected {expected:?}, got {actual:?}"),
        }
    }
    instance.stop().await.unwrap();
}
