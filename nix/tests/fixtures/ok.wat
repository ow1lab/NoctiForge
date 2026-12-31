(module
  (memory (export "memory") 1)
  (data (i32.const 8) "\0a\02ok")
  (func (export "alloc") (param i32) (result i32) i32.const 1024)
  (func (export "dealloc") (param i32 i32))
  (func (export "run") (param i32 i32) (result i64) i64.const 34359738372)
)
