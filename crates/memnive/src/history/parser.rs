//! Embedded typed projection, with no WASI or host imports.
use wasmi::{Config, Engine, Instance, Linker, Module, Store, StoreLimits, StoreLimitsBuilder};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
pub const MAX_RECORD_BYTES: usize = memnive_protocol::frame::MAX_JSON_PAYLOAD_BYTES;
const MAX_MEMORY_BYTES: usize = 64 * 1024 * 1024;
// Fuel bounds the parser's work per record and grows with the record, so the
// largest accepted record still parses. A 1.5 MB message uses about 175 units
// per byte; an 8 MiB record gets about 2.3 billion.
const BASE_FUEL: u64 = 100_000_000;
const FUEL_PER_BYTE: u64 = 256;
const GUEST: &[u8] = include_bytes!("../../assets/history-parser.wasm");

#[derive(Debug)]
pub(crate) enum ParseError {
    Record,
    Parser,
}

pub(crate) struct HistoryParser {
    engine: Engine,
    module: Module,
}
impl HistoryParser {
    pub fn new() -> Result<Self> {
        Self::module(GUEST)
    }
    fn module(bytes: &[u8]) -> Result<Self> {
        let mut config = Config::default();
        config
            .consume_fuel(true)
            .allow_start_fn(false)
            .wasm_multi_memory(false)
            .set_max_recursion_depth(1024)
            .set_max_stack_height(256 * 1024);
        let engine = Engine::new(&config);
        let module = Module::new(&engine, bytes)?;
        if module.imports().next().is_some() {
            return Err("history parser must not import host or WASI functions".into());
        }
        Ok(Self { engine, module })
    }
    fn instance(&self, fuel: u64) -> Result<(Store<StoreLimits>, Instance)> {
        let limits = StoreLimitsBuilder::new()
            .memory_size(MAX_MEMORY_BYTES)
            .memories(1)
            .tables(1)
            .table_elements(4096)
            .instances(1)
            .trap_on_grow_failure(true)
            .build();
        let mut store = Store::new(&self.engine, limits);
        store.limiter(|limits| limits);
        store.set_fuel(fuel)?;
        // An empty linker supplies no filesystem, network, environment, process,
        // clock, or host callbacks. No WASI implementation is included.
        let instance = Linker::new(&self.engine).instantiate_and_start(&mut store, &self.module)?;
        Ok((store, instance))
    }
    pub fn session(&self) -> HistorySession<'_> {
        HistorySession {
            parser: self,
            vm: None,
        }
    }

    #[cfg(test)]
    pub fn parse(&self, input: &[u8]) -> std::result::Result<super::Projection, ParseError> {
        self.session().parse(input)
    }
}

pub(crate) struct HistorySession<'a> {
    parser: &'a HistoryParser,
    vm: Option<(Store<StoreLimits>, Instance)>,
}

impl HistorySession<'_> {
    pub fn parse(&mut self, input: &[u8]) -> std::result::Result<super::Projection, ParseError> {
        self.call("parse", input)
    }
    pub fn parse_claude(
        &mut self,
        input: &[u8],
    ) -> std::result::Result<Option<super::claude_projection::Row>, ParseError> {
        self.call("parse_claude", input)
    }
    pub fn parse_agy(
        &mut self,
        input: &[u8],
    ) -> std::result::Result<Option<super::agy_projection::Step>, ParseError> {
        self.call_with_limit(
            "parse_agy",
            input,
            super::reader::agy::MAX_CONVERSATION_BYTES as usize,
        )
    }

    fn call<T: serde::de::DeserializeOwned>(
        &mut self,
        export: &str,
        input: &[u8],
    ) -> std::result::Result<T, ParseError> {
        self.call_with_limit(export, input, MAX_RECORD_BYTES)
    }

    fn call_with_limit<T: serde::de::DeserializeOwned>(
        &mut self,
        export: &str,
        input: &[u8],
        limit: usize,
    ) -> std::result::Result<T, ParseError> {
        if input.len() > limit {
            return Err(ParseError::Record);
        }
        let fuel = BASE_FUEL + FUEL_PER_BYTE * input.len() as u64;
        // Only return a healthy instance to this file's session.
        let (mut store, instance) = match self.vm.take() {
            Some((mut store, instance)) => {
                store.set_fuel(fuel).map_err(|_| ParseError::Parser)?;
                (store, instance)
            }
            None => self.parser.instance(fuel).map_err(|_| ParseError::Parser)?,
        };
        let memory = instance
            .get_memory(&store, "memory")
            .ok_or(ParseError::Parser)?;
        let allocate = instance
            .get_typed_func::<i32, i32>(&store, "allocate")
            .map_err(|_| ParseError::Parser)?;
        let parse = instance
            .get_typed_func::<(i32, i32), i64>(&store, export)
            .map_err(|_| ParseError::Parser)?;
        let pointer = allocate
            .call(&mut store, input.len() as i32)
            .map_err(|_| ParseError::Record)?;
        memory
            .write(&mut store, pointer as u32 as usize, input)
            .map_err(|_| ParseError::Record)?;
        let output = parse
            .call(&mut store, (pointer, input.len() as i32))
            .map_err(|_| ParseError::Record)? as u64;
        let length = (output >> 32) as usize;
        if length > limit + 1024 {
            return Err(ParseError::Record);
        }
        let output_pointer = output as u32;
        let reply = memory
            .data(&store)
            .get(output_pointer as usize..)
            .and_then(|bytes| bytes.get(..length))
            .ok_or(ParseError::Record)?;
        let result = serde_json::from_slice(reply).map_err(|_| ParseError::Record)?;
        let release = instance
            .get_typed_func::<(i32, i32), ()>(&store, "release")
            .map_err(|_| ParseError::Parser)?;
        for allocation in [
            (output_pointer as i32, length as i32),
            (pointer, input.len() as i32),
        ] {
            release
                .call(&mut store, allocation)
                .map_err(|_| ParseError::Record)?;
        }
        self.vm = Some((store, instance));
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_guest_inputs_accept_null_and_allocate_zero() {
        let parser = HistoryParser::new().unwrap();
        let (mut store, instance) = parser.instance(BASE_FUEL).unwrap();
        let allocate = instance
            .get_typed_func::<i32, i32>(&store, "allocate")
            .unwrap();
        let release = instance
            .get_typed_func::<(i32, i32), ()>(&store, "release")
            .unwrap();
        let memory = instance.get_memory(&store, "memory").unwrap();
        for name in ["parse", "parse_claude", "parse_agy"] {
            let parse = instance
                .get_typed_func::<(i32, i32), i64>(&store, name)
                .unwrap();
            let empty = allocate.call(&mut store, 0).unwrap();
            let mut project = |pointer| {
                let output = parse.call(&mut store, (pointer, 0)).unwrap() as u64;
                let start = output as u32 as usize;
                let len = (output >> 32) as usize;
                let value: serde_json::Value =
                    serde_json::from_slice(&memory.data(&store)[start..start + len]).unwrap();
                release
                    .call(&mut store, (start as i32, len as i32))
                    .unwrap();
                release.call(&mut store, (pointer, 0)).unwrap();
                value
            };
            assert_eq!(project(0), project(empty), "{name}");
        }
    }

    #[test]
    fn embedded_guest_has_no_os_imports_and_parser_rejects_them() {
        let embedded = HistoryParser::new().unwrap();
        assert!(embedded.module.imports().next().is_none());
        for (namespace, operation) in [
            ("wasi_snapshot_preview1", "path_open"),
            ("wasi_snapshot_preview1", "fd_read"),
            ("wasi_snapshot_preview1", "fd_write"),
            ("wasi_snapshot_preview1", "sock_connect"),
            ("wasi_snapshot_preview1", "environ_get"),
            ("host", "spawn"),
        ] {
            let bytes = wat::parse_str(format!(
                r#"(module (import "{namespace}" "{operation}" (func)))"#
            ))
            .unwrap();
            assert!(
                HistoryParser::module(&bytes).is_err(),
                "{namespace}.{operation}"
            );
        }
    }

    #[test]
    fn guest_traps_on_fuel_exhaustion_memory_limit_and_out_of_bounds_read() {
        use wasmi::TrapCode;

        let bytes = wat::parse_str(
            r#"
            (module (memory 1)
                (func (export "loop") (loop $again (br $again)))
                (func (export "grow") (drop (memory.grow (i32.const 1024))))
                (func (export "read") (drop (i32.load (i32.const 65536)))))
        "#,
        )
        .unwrap();
        let parser = HistoryParser::module(&bytes).unwrap();
        for (export, expected) in [
            ("loop", TrapCode::OutOfFuel),
            ("grow", TrapCode::GrowthOperationLimited),
            ("read", TrapCode::MemoryOutOfBounds),
        ] {
            let (mut store, instance) = parser.instance(10_000).unwrap();
            let probe = instance.get_typed_func::<(), ()>(&store, export).unwrap();
            assert_eq!(
                probe.call(&mut store, ()).unwrap_err().as_trap_code(),
                Some(expected),
                "{export}"
            );
        }
    }

    #[test]
    fn parser_rejects_start_function_and_excessive_initial_memory() {
        let start = wat::parse_str("(module (func $start) (start $start))").unwrap();
        assert!(HistoryParser::module(&start).is_err());

        let memory = wat::parse_str("(module (memory 1025))").unwrap();
        assert!(
            HistoryParser::module(&memory)
                .unwrap()
                .instance(BASE_FUEL)
                .is_err()
        );
    }

    #[test]
    fn oversized_records_are_rejected_before_entering_the_guest() {
        let parser = HistoryParser::new().unwrap();
        let mut session = parser.session();
        session.parse(b"{}").unwrap();
        let fuel = session.vm.as_ref().unwrap().0.get_fuel().unwrap();
        let bytes = vec![b' '; super::super::reader::agy::MAX_CONVERSATION_BYTES as usize + 1];
        let oversized = &bytes[..MAX_RECORD_BYTES + 1];
        assert!(matches!(session.parse(oversized), Err(ParseError::Record)));
        assert!(matches!(
            session.parse_claude(oversized),
            Err(ParseError::Record)
        ));
        assert!(matches!(session.parse_agy(&bytes), Err(ParseError::Record)));
        assert_eq!(session.vm.as_ref().unwrap().0.get_fuel().unwrap(), fuel);
    }

    #[test]
    fn guest_parse_trap_is_a_record_error() {
        let wasm = wat::parse_str(
            r#"(module
                (memory (export "memory") 1)
                (func (export "allocate") (param i32) (result i32) i32.const 0)
                (func (export "parse") (param i32 i32) (result i64) unreachable))"#,
        )
        .unwrap();
        let parser = HistoryParser::module(&wasm).unwrap();
        assert!(matches!(parser.parse(b"{}"), Err(ParseError::Record)));
    }

    #[test]
    fn session_reuses_bounded_memory_and_refills_fuel() {
        let parser = HistoryParser::new().unwrap();
        let mut session = parser.session();
        let text = "sample".repeat(2048);
        let line = format!(r#"{{"type":"user","message":{{"content":"{text}"}}}}"#);
        let parse = |session: &mut HistorySession<'_>| {
            let row = session.parse_claude(line.as_bytes()).unwrap().unwrap();
            assert!(
                matches!(row.event, super::super::claude_projection::Event::User { text: body, .. } if body == text)
            );
        };
        parse(&mut session);
        parse(&mut session);
        let (store, instance) = session.vm.as_ref().unwrap();
        let memory = instance.get_memory(store, "memory").unwrap();
        let warm_size = memory.data_size(store);
        for _ in 0..256 {
            session.vm.as_mut().unwrap().0.set_fuel(0).unwrap();
            parse(&mut session);
            assert_eq!(memory.data_size(&session.vm.as_ref().unwrap().0), warm_size);
        }
        let remaining = session.vm.as_ref().unwrap().0.get_fuel().unwrap();
        assert!(remaining < BASE_FUEL + FUEL_PER_BYTE * line.len() as u64);
    }

    #[test]
    fn trapped_or_invalid_reply_is_discarded_before_the_next_row() {
        let parser = HistoryParser::new().unwrap();
        let mut session = parser.session();
        let line = br#"{"type":"turn_context","payload":{"cwd":"after"}}"#;
        let expected = super::super::Projection::Context {
            cwd: Some("after".into()),
        };
        assert_eq!(session.parse(line).unwrap(), expected);
        assert!(matches!(
            session.call::<bool>("parse", line),
            Err(ParseError::Record)
        ));
        assert!(session.vm.is_none());
        assert_eq!(session.parse(line).unwrap(), expected);
    }

    #[test]
    fn missing_guest_exports_are_a_parser_error() {
        let parser = HistoryParser::module(b"\0asm\x01\0\0\0").unwrap();
        assert!(matches!(parser.parse(b"{}"), Err(ParseError::Parser)));
    }
}
