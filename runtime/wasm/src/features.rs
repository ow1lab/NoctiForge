use runtime_core::RuntimeError;
use wasmparser::{
    AbstractHeapType, CompositeInnerType, HeapType, MemoryType, Operator, Parser, Payload, TypeRef,
    ValType,
};

// Result::map_err transfers ownership of its error to this conversion callback.
#[allow(clippy::needless_pass_by_value)]
fn parse_error(error: wasmparser::BinaryReaderError) -> RuntimeError {
    RuntimeError::Start(error.to_string())
}

const fn memory(memory: MemoryType) -> Result<(), RuntimeError> {
    if memory.shared {
        return Err(RuntimeError::UnsupportedFeature("shared memory"));
    }
    if memory.memory64 {
        return Err(RuntimeError::UnsupportedFeature("memory64"));
    }
    Ok(())
}

fn value_type(ty: ValType) -> Result<(), RuntimeError> {
    if let ValType::Ref(reference) = ty {
        if matches!(
            reference.heap_type(),
            HeapType::Abstract {
                ty: AbstractHeapType::Any
                    | AbstractHeapType::None
                    | AbstractHeapType::NoExtern
                    | AbstractHeapType::NoFunc
                    | AbstractHeapType::Eq
                    | AbstractHeapType::Struct
                    | AbstractHeapType::Array
                    | AbstractHeapType::I31,
                ..
            }
        ) {
            return Err(RuntimeError::UnsupportedFeature("WASM GC"));
        }
        if matches!(
            reference.heap_type(),
            HeapType::Abstract { shared: true, .. }
        ) {
            return Err(RuntimeError::UnsupportedFeature(
                "shared-everything threads",
            ));
        }
    }
    Ok(())
}

const fn unsupported_operator(operator: &Operator<'_>) -> Option<&'static str> {
    macro_rules! classify {
        ($( @$proposal:ident $op:ident $({ $($arg:ident: $argty:ty),* })? => $visit:ident ($($ann:tt)*))*) => {
            match operator {
                $(Operator::$op $({ $($arg: _),* })? => classify!(proposal @$proposal),)*
                _ => None,
            }
        };
        (proposal @threads) => { Some("threads") };
        (proposal @shared_everything_threads) => { Some("shared-everything threads") };
        (proposal @gc) => { Some("WASM GC") };
        (proposal @$proposal:ident) => { None };
    }
    wasmparser::for_each_operator!(classify)
}

/// Identify unsupported features structurally, never by interpreting diagnostics.
/// Wasmtime still validates the entire module under the restricted configuration.
pub fn check(artifact: &[u8]) -> Result<(), RuntimeError> {
    for payload in Parser::new(0).parse_all(artifact) {
        match payload.map_err(parse_error)? {
            Payload::MemorySection(memories) => {
                for entry in memories {
                    memory(entry.map_err(parse_error)?)?;
                }
            }
            Payload::ImportSection(imports) => {
                for entry in imports.into_imports() {
                    match entry.map_err(parse_error)?.ty {
                        TypeRef::Memory(ty) => memory(ty)?,
                        TypeRef::Table(ty) => value_type(ValType::Ref(ty.element_type))?,
                        TypeRef::Global(ty) => value_type(ty.content_type)?,
                        _ => {}
                    }
                }
            }
            Payload::TypeSection(types) => {
                for group in types {
                    for ty in group.map_err(parse_error)?.types() {
                        if ty.composite_type.shared {
                            return Err(RuntimeError::UnsupportedFeature(
                                "shared-everything threads",
                            ));
                        }
                        match &ty.composite_type.inner {
                            CompositeInnerType::Array(_) | CompositeInnerType::Struct(_) => {
                                return Err(RuntimeError::UnsupportedFeature("WASM GC"));
                            }
                            CompositeInnerType::Func(function) => {
                                for ty in function.params().iter().chain(function.results()) {
                                    value_type(*ty)?;
                                }
                            }
                            CompositeInnerType::Cont(_) => {}
                        }
                    }
                }
            }
            Payload::TableSection(tables) => {
                for table in tables {
                    value_type(ValType::Ref(table.map_err(parse_error)?.ty.element_type))?;
                }
            }
            Payload::GlobalSection(globals) => {
                for global in globals {
                    value_type(global.map_err(parse_error)?.ty.content_type)?;
                }
            }
            Payload::CodeSectionEntry(body) => {
                for local in body.get_locals_reader().map_err(parse_error)? {
                    value_type(local.map_err(parse_error)?.1)?;
                }
                let mut operators = body.get_operators_reader().map_err(parse_error)?;
                while !operators.eof() {
                    if let Some(feature) =
                        unsupported_operator(&operators.read().map_err(parse_error)?)
                    {
                        return Err(RuntimeError::UnsupportedFeature(feature));
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}
