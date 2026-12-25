use runtime_core::RuntimeError;
use wasmparser::{
    AbstractHeapType, BlockType, CompositeInnerType, HeapType, MemoryType, Operator, Parser,
    Payload, TypeRef, ValType,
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

fn table(ty: wasmparser::TableType) -> Result<(), RuntimeError> {
    if ty.shared {
        return Err(RuntimeError::UnsupportedFeature(
            "shared-everything threads",
        ));
    }
    if ty.table64 {
        return Err(RuntimeError::UnsupportedFeature("memory64"));
    }
    value_type(ValType::Ref(ty.element_type))
}

fn global(ty: wasmparser::GlobalType) -> Result<(), RuntimeError> {
    if ty.shared {
        return Err(RuntimeError::UnsupportedFeature(
            "shared-everything threads",
        ));
    }
    value_type(ty.content_type)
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
        if !reference.is_nullable() || matches!(reference.heap_type(), HeapType::Concrete(_)) {
            return Err(RuntimeError::UnsupportedFeature("function references"));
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
        (proposal @function_references) => { Some("function references") };
        (proposal @$proposal:ident) => { None };
    }
    wasmparser::for_each_operator!(classify)
}

fn operators(mut reader: wasmparser::OperatorsReader<'_>) -> Result<(), RuntimeError> {
    while !reader.eof() {
        let operator = reader.read().map_err(parse_error)?;
        if let Some(feature) = unsupported_operator(&operator) {
            return Err(RuntimeError::UnsupportedFeature(feature));
        }
        // Older opcodes can carry newer typed/nullability immediates, including
        // in initializer expressions that are outside function bodies.
        match operator {
            Operator::RefNull { hty } => {
                if let Some(reference) = wasmparser::RefType::new(true, hty) {
                    value_type(ValType::Ref(reference))?;
                }
            }
            Operator::TypedSelectMulti { tys } => {
                for ty in tys {
                    value_type(ty)?;
                }
            }
            Operator::TypedSelect { ty }
            | Operator::Block {
                blockty: BlockType::Type(ty),
            }
            | Operator::Loop {
                blockty: BlockType::Type(ty),
            }
            | Operator::If {
                blockty: BlockType::Type(ty),
            } => value_type(ty)?,
            _ => {}
        }
    }
    Ok(())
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
                        TypeRef::Table(ty) => table(ty)?,
                        TypeRef::Global(ty) => global(ty)?,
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
                for entry in tables {
                    let entry = entry.map_err(parse_error)?;
                    table(entry.ty)?;
                    if let wasmparser::TableInit::Expr(expression) = entry.init {
                        operators(expression.get_operators_reader())?;
                    }
                }
            }
            Payload::GlobalSection(globals) => {
                for entry in globals {
                    let entry = entry.map_err(parse_error)?;
                    global(entry.ty)?;
                    operators(entry.init_expr.get_operators_reader())?;
                }
            }
            Payload::ElementSection(elements) => {
                for entry in elements {
                    let entry = entry.map_err(parse_error)?;
                    if let wasmparser::ElementKind::Active { offset_expr, .. } = entry.kind {
                        operators(offset_expr.get_operators_reader())?;
                    }
                    if let wasmparser::ElementItems::Expressions(ty, expressions) = entry.items {
                        value_type(ValType::Ref(ty))?;
                        for expression in expressions {
                            operators(expression.map_err(parse_error)?.get_operators_reader())?;
                        }
                    }
                }
            }
            Payload::DataSection(data) => {
                for entry in data {
                    if let wasmparser::DataKind::Active { offset_expr, .. } =
                        entry.map_err(parse_error)?.kind
                    {
                        operators(offset_expr.get_operators_reader())?;
                    }
                }
            }
            Payload::CodeSectionEntry(body) => {
                for local in body.get_locals_reader().map_err(parse_error)? {
                    value_type(local.map_err(parse_error)?.1)?;
                }
                operators(body.get_operators_reader().map_err(parse_error)?)?;
            }
            _ => {}
        }
    }
    Ok(())
}
