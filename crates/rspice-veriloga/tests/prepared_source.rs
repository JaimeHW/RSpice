use rspice_veriloga::{
    CompileResult, CompilerOptions, NoPipelineControl, PreparedRuntimeSource, SourceProviderLimits,
    VerilogACompiler,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static NONCE: AtomicU64 = AtomicU64::new(0);

struct Sources(PathBuf);
impl Sources {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "rspice-prepared-source-{}-{}",
            std::process::id(),
            NONCE.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn write(&self, name: &str, source: &str) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, source).unwrap();
        path
    }
}
impl Drop for Sources {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The whole source closure of `root`, unbounded and never cancelled.
fn prepare(compiler: &VerilogACompiler, root: &Path) -> CompileResult<PreparedRuntimeSource> {
    compiler.prepare_file_runtime_source_with_limits_and_control(
        root,
        SourceProviderLimits::UNBOUNDED,
        &NoPipelineControl,
    )
}

#[test]
fn limited_filesystem_preprocessing_admits_sources_before_reading_or_decoding() {
    use rspice_veriloga::Preprocessor;
    use rspice_veriloga::preprocessor::SourceResource;

    let files = Sources::new();
    let root = files.write("root.va", "`include \"child.va\"\n");
    let child = files.0.join("child.va");
    std::fs::write(&child, vec![0xff; 1024]).unwrap();
    for (input, limits, expected) in [
        (
            &child,
            SourceProviderLimits {
                max_total_source_bytes: 128,
                ..SourceProviderLimits::UNBOUNDED
            },
            SourceResource::TotalSourceBytes,
        ),
        (
            &root,
            SourceProviderLimits {
                max_total_source_bytes: 128,
                ..SourceProviderLimits::UNBOUNDED
            },
            SourceResource::TotalSourceBytes,
        ),
        (
            &root,
            SourceProviderLimits {
                max_dependencies: 1,
                ..SourceProviderLimits::UNBOUNDED
            },
            SourceResource::Dependencies,
        ),
    ] {
        let error = Preprocessor::new()
            .preprocess_file_with_limits(input, limits)
            .unwrap_err();
        assert_eq!(
            error.file.as_ref().unwrap().canonicalize().unwrap(),
            child.canonicalize().unwrap()
        );
        assert!(
            error.io_error.is_none(),
            "source was decoded before admission: {error:?}"
        );
        assert_eq!(
            error
                .resource_limit
                .expect("typed source budget refusal")
                .resource,
            expected
        );
    }
}

#[test]
fn root_line_limits_stop_loading_before_later_invalid_utf8() {
    use rspice_veriloga::SourceProvider;
    use rspice_veriloga::preprocessor::{BoundedFileSystemSourceProvider, SourceResource};

    let files = Sources::new();
    let root = files.0.join("root.va");
    let mut source = b"// first\n// second\n".to_vec();
    source.extend(vec![b'x'; 65536]);
    source.push(0xff);
    std::fs::write(&root, source).unwrap();
    let provider = BoundedFileSystemSourceProvider::new(
        SourceProviderLimits::UNBOUNDED,
        usize::MAX,
        1,
        &NoPipelineControl,
    );
    let error = provider.load_root(&root).unwrap_err();
    assert!(error.io_error.is_none(), "{error:?}");
    let limit = error.resource_limit.expect("line limit precedes decoding");
    assert_eq!(limit.resource, SourceResource::RootLines);
    assert_eq!(limit.limit, 1);
    assert!(limit.requested > 1);
}

#[test]
fn streaming_line_admission_matches_text_lines_at_chunk_boundaries() {
    use rspice_veriloga::SourceProvider;
    use rspice_veriloga::preprocessor::{BoundedFileSystemSourceProvider, SourceResource};

    let files = Sources::new();
    for source in [
        String::new(),
        "\n".into(),
        "\r\n".into(),
        "a\rb".into(),
        "a\n\nb".into(),
        "a\r\n\r\nb\r\n".into(),
        format!("{}\r\nlast", "x".repeat(16383)),
        format!("{}\u{3bb}\nlast\n", "x".repeat(16383)),
    ] {
        let root = files.write("lines.va", &source);
        let count = source.lines().count();
        let provider = BoundedFileSystemSourceProvider::new(
            SourceProviderLimits::UNBOUNDED,
            usize::MAX,
            count,
            &NoPipelineControl,
        );
        assert_eq!(provider.load_root(&root).unwrap().source, source);
        if count > 0 {
            let provider = BoundedFileSystemSourceProvider::new(
                SourceProviderLimits::UNBOUNDED,
                usize::MAX,
                count - 1,
                &NoPipelineControl,
            );
            let failure = provider
                .load_root(&root)
                .unwrap_err()
                .resource_limit
                .unwrap();
            assert_eq!(failure.resource, SourceResource::RootLines);
            assert_eq!(failure.requested, count);
        }
    }
}

#[test]
fn logical_names_are_opt_in_and_do_not_change_nested_search_or_source_admission() {
    use rspice_veriloga::SourceProvider;
    use rspice_veriloga::preprocessor::{BoundedFileSystemSourceProvider, SourceResource};

    let files = Sources::new();
    let root = files.0.join("project");
    std::fs::create_dir_all(root.join("ip")).unwrap();
    let header = files.write("project/ip/config.svh", "// config");
    files.write("project/ip/leaf.svh", "local");
    let outside = files.write("leaf.svh", "external");
    let provider = || {
        BoundedFileSystemSourceProvider::new(
            SourceProviderLimits {
                max_dependencies: 3,
                ..SourceProviderLimits::UNBOUNDED
            },
            usize::MAX,
            usize::MAX,
            &NoPipelineControl,
        )
    };
    assert_eq!(
        provider().load_root(&header).unwrap().logical_path,
        header.canonicalize().unwrap()
    );
    let logical = provider().with_logical_root(&root).unwrap();
    let id = logical.load_root(&header).unwrap().logical_path;
    assert_eq!(id, Path::new("ip/config.svh"));
    let child = logical
        .resolve_include(Some(&id), std::slice::from_ref(&files.0), "leaf.svh")
        .unwrap()
        .unwrap();
    assert_eq!(child.logical_path, Path::new("ip/leaf.svh"));
    assert_eq!(child.source, "local");
    assert_eq!(
        logical.load_root(&outside).unwrap().logical_path,
        outside.canonicalize().unwrap()
    );
    // A second spelling still consumes one dependency. A distinct file
    // under the same root must pass the same canonical budget checks.
    assert_eq!(
        logical
            .load_root(&root.join("ip/../ip/config.svh"))
            .unwrap()
            .logical_path,
        id
    );
    let extra = files.write("project/more.svh", "extra");
    assert_eq!(
        logical
            .load_root(&extra)
            .unwrap_err()
            .resource_limit
            .unwrap()
            .resource,
        SourceResource::Dependencies
    );
}

#[test]
fn filesystem_sources_reject_directories_without_changing_include_precedence() {
    use rspice_veriloga::preprocessor::{
        BoundedFileSystemSourceProvider, FileSystemSourceProvider,
    };
    use rspice_veriloga::{Preprocessor, SourceProvider};

    let files = Sources::new();
    let blocked = files.0.join("blocked.va");
    std::fs::create_dir(&blocked).unwrap();
    let fallback = files.0.join("fallback");
    std::fs::create_dir(&fallback).unwrap();
    std::fs::write(fallback.join("blocked.va"), "module other; endmodule\n").unwrap();
    let root = files.write("root.va", "`include \"blocked.va\"\n");
    let bounded = BoundedFileSystemSourceProvider::new(
        SourceProviderLimits::UNBOUNDED,
        usize::MAX,
        usize::MAX,
        &NoPipelineControl,
    );
    for provider in [&FileSystemSourceProvider as &dyn SourceProvider, &bounded] {
        for included in [false, true] {
            let mut pp = Preprocessor::new();
            pp.add_include_path(fallback.clone());
            let error = pp
                .preprocess_provider_root(provider, if included { &root } else { &blocked })
                .unwrap_err();
            assert_eq!(
                error.file.as_ref().unwrap().canonicalize().unwrap(),
                blocked.canonicalize().unwrap()
            );
            assert_eq!(
                error.io_error.as_ref().unwrap().kind(),
                std::io::ErrorKind::Other
            );
            assert!(error.message.contains("regular file"), "{error}");
        }
    }
}

#[cfg(unix)]
#[test]
fn filesystem_sources_reject_fifos_without_waiting_for_a_writer() {
    use rspice_veriloga::preprocessor::{
        BoundedFileSystemSourceProvider, FileSystemSourceProvider,
    };
    use rspice_veriloga::{Preprocessor, SourceProvider};

    let files = Sources::new();
    let fifo = files.0.join("pipe.va");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    let root = files.write("root.va", "`include \"pipe.va\"\n");
    for bounded in [false, true] {
        for included in [false, true] {
            let requested = if included { root.clone() } else { fifo.clone() };
            let (sender, receiver) = std::sync::mpsc::channel();
            let worker = std::thread::spawn(move || {
                let bounded_provider = BoundedFileSystemSourceProvider::new(
                    SourceProviderLimits::UNBOUNDED,
                    usize::MAX,
                    usize::MAX,
                    &NoPipelineControl,
                );
                let provider: &dyn SourceProvider = if bounded {
                    &bounded_provider
                } else {
                    &FileSystemSourceProvider
                };
                let result = Preprocessor::new().preprocess_provider_root(provider, &requested);
                let _ = sender.send(result);
            });
            // Do not join a blocked reader if this regresses: the assertion
            // must fail promptly rather than hang the whole test process.
            let error = receiver
                .recv_timeout(std::time::Duration::from_secs(5))
                .expect("filesystem source admission waited for a FIFO writer")
                .unwrap_err();
            worker.join().unwrap();
            assert!(error.message.contains("regular file"), "{error}");
            assert_eq!(
                error.file.as_ref().unwrap().canonicalize().unwrap(),
                fifo.canonicalize().unwrap()
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn filesystem_sources_still_follow_symlinks_to_regular_files() {
    use rspice_veriloga::SourceProvider;
    use rspice_veriloga::preprocessor::{
        BoundedFileSystemSourceProvider, FileSystemSourceProvider,
    };

    let files = Sources::new();
    let source = "module linked; endmodule\n";
    let target = files.write("target.va", source);
    let alias = files.0.join("alias.va");
    std::os::unix::fs::symlink(&target, &alias).unwrap();
    let bounded = BoundedFileSystemSourceProvider::new(
        SourceProviderLimits::UNBOUNDED,
        usize::MAX,
        usize::MAX,
        &NoPipelineControl,
    );
    for provider in [&FileSystemSourceProvider as &dyn SourceProvider, &bounded] {
        let document = provider.load_root(&alias).unwrap();
        assert_eq!(document.logical_path, target.canonicalize().unwrap());
        assert_eq!(document.source, source);
    }
}

#[test]
fn post_preparation_errors_keep_frozen_include_locations() {
    use rspice_veriloga::{CompileDiagnosticPhase, VirtualCompileLimits, VirtualSourceBundle};

    // An undeclared name is refused by semantic analysis, during preparation;
    // a table that is neither inline data nor a readable file is refused by
    // code generation, after it.
    for (body, line, token) in [
        (
            "analog I(p,n) <+ $table_model(V(p,n), \"missing.tbl\", \"1L\");",
            4,
            "missing.tbl",
        ),
        (
            "`define BAD $table_model(V(p,n), \"missing.tbl\", \"1L\")\r\nanalog I(p,n) <+ `BAD;",
            5,
            "`BAD",
        ),
    ] {
        let files = Sources::new();
        let root = files.write("root.va", "`include \"child.va\"\n");
        let source = format!(
            "// original \u{3b1}\r\nmodule bad(p,n);\r\ninout p,n; electrical p,n;\r\n{body}\r\nendmodule\r\n"
        );
        let child = files.write("child.va", &source).canonicalize().unwrap();
        let compiler = VerilogACompiler::default();
        let prepared = prepare(&compiler, &root).unwrap();
        // A later edit must not redefine the bytes the compiler consumed.
        files.write("child.va", "this is a different document\n");
        let error = prepared.compile_runtime(None).unwrap_err();
        let diagnostics = prepared.diagnostics_for_error(&error);
        assert_eq!(diagnostics.len(), 1);
        let diagnostic = &diagnostics[0];
        assert_eq!(diagnostic.phase, CompileDiagnosticPhase::CodeGeneration);
        assert_eq!(diagnostic.code, "VA-CODEGEN-INVALID-EXPRESSION");
        assert_eq!(
            PathBuf::from(diagnostic.path.as_ref().unwrap())
                .canonicalize()
                .unwrap(),
            child
        );
        assert_eq!(diagnostic.line, Some(line));
        assert!(
            source[diagnostic.byte_start.unwrap()..diagnostic.byte_end.unwrap()].contains(token)
        );

        let bundle = VirtualSourceBundle::from_sources(
            "root.va",
            [
                ("root.va", "`include \"child.va\"\n"),
                ("child.va", &source),
            ],
        )
        .unwrap();
        let virtual_prepared = compiler
            .prepare_virtual_runtime_source(&bundle, VirtualCompileLimits::default())
            .unwrap();
        let failure = virtual_prepared.compile_runtime("bad").unwrap_err();
        assert_eq!(failure.diagnostics.len(), 1);
        let virtual_diagnostic = &failure.diagnostics[0];
        assert_eq!(virtual_diagnostic.logical_path.as_deref(), Some("child.va"));
        assert_eq!(virtual_diagnostic.source.as_deref(), Some(source.as_str()));
        assert_eq!(virtual_diagnostic.code, diagnostic.code);
        assert_eq!(virtual_diagnostic.line, diagnostic.line);
        assert_eq!(virtual_diagnostic.column, diagnostic.column);
        assert_eq!(virtual_diagnostic.byte_start, diagnostic.byte_start);
        assert_eq!(virtual_diagnostic.byte_end, diagnostic.byte_end);
    }
}

#[test]
fn post_preparation_errors_without_spans_do_not_invent_locations() {
    let files = Sources::new();
    let root = files.write(
        "root.va",
        "module first; endmodule\nmodule second; endmodule\n",
    );
    let prepared = prepare(&VerilogACompiler::default(), &root).unwrap();
    let error = prepared.compile_runtime(None).unwrap_err();
    let diagnostics = prepared.diagnostics_for_error(&error);
    assert_eq!(diagnostics.len(), 1);
    let diagnostic = &diagnostics[0];
    assert_eq!(diagnostic.code, "VA-MODULE-SELECTION");
    assert!(diagnostic.path.is_none());
    assert!(diagnostic.line.is_none());
    assert!(diagnostic.column.is_none());
    assert!(diagnostic.byte_start.is_none());
    assert!(diagnostic.byte_end.is_none());
}

#[test]
fn runtime_preparation_retains_source_limits_and_original_compiler_locations() {
    use rspice_veriloga::ProviderCompileError;
    use rspice_veriloga::preprocessor::SourceResource;

    let files = Sources::new();
    let root = files.write("root.va", "`include \"child.va\"\n");
    let child = files.write(
        "child.va",
        &format!("// header\nmodule broken({};\n", "port".repeat(1024)),
    );
    let compiler = VerilogACompiler::default();
    for (limits, resource, limit) in [
        (
            SourceProviderLimits {
                max_include_depth: 1,
                ..SourceProviderLimits::UNBOUNDED
            },
            SourceResource::IncludeDepth,
            1,
        ),
        (
            SourceProviderLimits {
                max_total_source_bytes: 256,
                ..SourceProviderLimits::UNBOUNDED
            },
            SourceResource::TotalSourceBytes,
            256,
        ),
        (
            SourceProviderLimits {
                max_expanded_bytes: 256,
                ..SourceProviderLimits::UNBOUNDED
            },
            SourceResource::ExpandedBytes,
            256,
        ),
    ] {
        let error = compiler
            .prepare_file_runtime_source_with_diagnostics(&root, limits, &NoPipelineControl)
            .unwrap_err();
        let ProviderCompileError::Source(error) = error else {
            panic!("{error:?}")
        };
        let failure = error.resource_limit.unwrap();
        assert_eq!(failure.resource, resource);
        assert_eq!(failure.limit, limit);
        assert!(failure.requested > limit);
    }
    let error = compiler
        .prepare_file_runtime_source_with_diagnostics(
            &root,
            SourceProviderLimits::UNBOUNDED,
            &NoPipelineControl,
        )
        .unwrap_err();
    let ProviderCompileError::Compile { diagnostics, .. } = error else {
        panic!("{error:?}")
    };
    assert!(!diagnostics.is_empty());
    assert_eq!(diagnostics[0].line, Some(2));
    // Shown without the Windows verbatim prefix; the same file.
    assert_eq!(
        PathBuf::from(diagnostics[0].path.as_ref().unwrap())
            .canonicalize()
            .unwrap(),
        child.canonicalize().unwrap()
    );

    let missing = files.0.join("missing.va");
    let error = compiler
        .prepare_file_runtime_source_with_diagnostics(
            &missing,
            SourceProviderLimits::UNBOUNDED,
            &NoPipelineControl,
        )
        .unwrap_err();
    let ProviderCompileError::Source(error) = error else {
        panic!("{error:?}")
    };
    assert_eq!(error.io_error.unwrap().kind(), std::io::ErrorKind::NotFound);
    assert_eq!(error.file, Some(missing));
}

#[test]
fn runtime_preparation_cancels_during_source_reads_in_both_apis() {
    struct CancelDuringRead(std::sync::atomic::AtomicUsize);
    impl rspice_veriloga::PipelineControl for CancelDuringRead {
        fn is_cancelled(&self) -> bool {
            self.0.fetch_add(1, Ordering::SeqCst) >= 4
        }
    }
    let files = Sources::new();
    let root = files.write(
        "large.va",
        &format!("// {}\nmodule m; endmodule\n", "x".repeat(65536)),
    );
    let compiler = VerilogACompiler::default();
    let error = compiler
        .prepare_file_runtime_source_with_diagnostics(
            &root,
            SourceProviderLimits::UNBOUNDED,
            &CancelDuringRead(std::sync::atomic::AtomicUsize::new(0)),
        )
        .unwrap_err();
    assert!(
        matches!(error, rspice_veriloga::ProviderCompileError::Source(error) if error.cancelled)
    );
    let error = compiler
        .prepare_file_runtime_source_with_limits_and_control(
            &root,
            SourceProviderLimits::UNBOUNDED,
            &CancelDuringRead(std::sync::atomic::AtomicUsize::new(0)),
        )
        .unwrap_err();
    assert!(
        matches!(error, rspice_veriloga::CompileError::Cancelled(cancelled)
        if cancelled.phase == rspice_veriloga::PipelinePhase::Preprocess)
    );
}

#[test]
fn file_and_provider_compilation_retain_warnings_in_original_includes() {
    use rspice_veriloga::CompileDiagnosticSeverity;
    use rspice_veriloga::preprocessor::FileSystemSourceProvider;

    let files = Sources::new();
    let root = files.write("root.va", "`include \"child.va\"\n");
    let source = "module chatty(p,n);\ninout p,n; electrical p,n;\nanalog begin\n $display(\"hello\");\n I(p,n) <+ V(p,n);\nend\nendmodule\n";
    let child = files.write("child.va", source);
    // Discarding output tasks makes the included `$display` a warning.
    let compiler = VerilogACompiler::new(CompilerOptions {
        discard_output_tasks: true,
        ..CompilerOptions::default()
    });
    let from_file = compiler
        .compile_file_module_with_metadata_and_control(
            &root,
            None,
            &rspice_veriloga::NoPipelineControl,
        )
        .unwrap();
    let from_provider = compiler
        .compile_provider_module_with_metadata_and_control(
            &FileSystemSourceProvider,
            &root,
            None,
            &NoPipelineControl,
        )
        .unwrap();
    assert_eq!(from_file.diagnostics, from_provider.diagnostics);
    let prepared = prepare(&compiler, &root).unwrap();
    assert_eq!(prepared.diagnostics(), from_file.diagnostics);
    let runtime = prepared.compile_runtime(None).unwrap();
    assert_eq!(runtime.diagnostics, from_file.diagnostics);
    assert_eq!(from_file.diagnostics.len(), 1);
    let warning = &from_file.diagnostics[0];
    assert_eq!(warning.severity, CompileDiagnosticSeverity::Warning);
    assert_eq!(warning.code, "VA-SEM-NO-EFFECT-SYSTEM-TASK");
    assert_eq!(
        PathBuf::from(warning.path.as_ref().unwrap())
            .canonicalize()
            .unwrap(),
        child.canonicalize().unwrap()
    );
    assert_eq!(warning.line, Some(4));
    assert_eq!(warning.column, Some(2));
    assert!(source[warning.byte_start.unwrap()..warning.byte_end.unwrap()].contains("$display"));
}

#[test]
fn filesystem_loader_errors_retain_paths_kinds_and_error_sources() {
    use rspice_veriloga::preprocessor::{
        BoundedFileSystemSourceProvider, FileSystemSourceProvider,
    };
    use rspice_veriloga::{Preprocessor, SourceProvider};
    use std::error::Error as _;
    use std::io::ErrorKind;

    let mut files = Sources::new();
    files.0 = files.0.canonicalize().unwrap();
    let invalid = files.0.join("invalid.va");
    std::fs::write(&invalid, [0xff, 0xfe]).unwrap();
    let missing = files.0.join("missing.va");
    let bounded = BoundedFileSystemSourceProvider::new(
        SourceProviderLimits::UNBOUNDED,
        usize::MAX,
        usize::MAX,
        &NoPipelineControl,
    );
    for provider in [&FileSystemSourceProvider as &dyn SourceProvider, &bounded] {
        for (path, kind) in [
            (&invalid, ErrorKind::InvalidData),
            (&missing, ErrorKind::NotFound),
        ] {
            let error = provider.load_root(path).unwrap_err();
            assert_eq!(error.file.as_ref(), Some(path));
            assert_eq!(error.io_error.as_ref().unwrap().kind(), kind);
            let cloned = error.clone();
            assert_eq!(cloned.io_error.as_ref().unwrap().kind(), kind);
            assert!(cloned.source().unwrap().is::<std::io::Error>());
            assert!(!error.cancelled);
            assert!(error.resource_limit.is_none());
        }
        let root = files.write("root.va", "`include \"invalid.va\"\n");
        let error = Preprocessor::new()
            .preprocess_provider_root(provider, &root)
            .unwrap_err();
        assert_eq!(error.file.as_ref(), Some(&invalid));
        assert_eq!(
            error.io_error.as_ref().unwrap().kind(),
            ErrorKind::InvalidData
        );
    }
}

#[cfg(unix)]
#[test]
fn dangling_includes_cannot_fall_through_to_another_file_or_builtin() {
    use rspice_veriloga::preprocessor::{
        BoundedFileSystemSourceProvider, FileSystemSourceProvider,
    };
    use rspice_veriloga::{Preprocessor, SourceProvider};

    let mut files = Sources::new();
    files.0 = files.0.canonicalize().unwrap();
    let root = files.write("root.va", "`include \"disciplines.vams\"\n");
    let header = files.0.join("disciplines.vams");
    std::os::unix::fs::symlink(files.0.join("absent.vams"), &header).unwrap();
    let fallback = files.0.join("fallback");
    std::fs::create_dir(&fallback).unwrap();
    std::fs::write(fallback.join("disciplines.vams"), "// different model\n").unwrap();
    let bounded = BoundedFileSystemSourceProvider::new(
        SourceProviderLimits::UNBOUNDED,
        usize::MAX,
        usize::MAX,
        &NoPipelineControl,
    );
    for provider in [&FileSystemSourceProvider as &dyn SourceProvider, &bounded] {
        for paths in [vec![], vec![fallback.clone()]] {
            let mut preprocessor = Preprocessor::new();
            for path in paths {
                preprocessor.add_include_path(path);
            }
            let error = preprocessor
                .preprocess_provider_root(provider, &root)
                .unwrap_err();
            assert_eq!(error.file.as_ref(), Some(&header));
            assert_eq!(
                error.io_error.as_ref().unwrap().kind(),
                std::io::ErrorKind::NotFound
            );
        }
    }
}

#[test]
fn multiple_modules_compile_from_one_frozen_source_and_dependency_identity() {
    let files = Sources::new();
    let header = files.write("gain.vh", "`define GAIN 2\n");
    let root = files.write("models.va", "`include \"gain.vh\"\nmodule first(p,n); inout p,n; electrical p,n; parameter real gain=`GAIN; analog I(p,n)<+gain*V(p,n); endmodule\nmodule second(p,n); inout p,n; electrical p,n; parameter real gain=`GAIN; analog I(p,n)<+gain*V(p,n); endmodule\n");
    let compiler = VerilogACompiler::default();
    let prepared = prepare(&compiler, &root).unwrap();
    assert_eq!(
        prepared.module_names().collect::<Vec<_>>(),
        ["first", "second"]
    );
    let original_header = prepared
        .dependencies()
        .iter()
        .find(|dependency| dependency.path.ends_with("gain.vh"))
        .unwrap()
        .clone();
    assert_eq!(
        original_header.content_identity,
        *blake3::hash(b"`define GAIN 2\n").as_bytes()
    );
    // A prepared module must never re-open an include or attach its new bytes
    // to the behavior compiled from the old contents.
    std::fs::remove_file(&header).unwrap();
    for module in ["first", "second"] {
        let built = prepared.compile_runtime(Some(module)).unwrap();
        assert_eq!(built.canonical_ir.hir.parameters[0].default, Some(2.0));
        assert!(built.source_dependencies.contains(&original_header));
    }
    files.write("gain.vh", "`define GAIN 7\n");
    let changed = prepare(&compiler, &root).unwrap();
    assert_eq!(
        changed
            .compile_runtime(Some("second"))
            .unwrap()
            .canonical_ir
            .hir
            .parameters[0]
            .default,
        Some(7.0)
    );
    assert_ne!(
        changed.connect_specification().source_identity,
        prepared.connect_specification().source_identity
    );
    assert!(
        compiler
            .prepare_file_runtime_source_with_limits_and_control(
                &root,
                SourceProviderLimits {
                    max_total_source_bytes: 1,
                    ..SourceProviderLimits::UNBOUNDED
                },
                &NoPipelineControl,
            )
            .is_err()
    );
}

/// Several files prepared as one compilation unit, read in order (IEEE
/// 1364-2005 clause 19): a macro and a `timescale` reach the next file, a
/// module instantiates one of another file, the unit says which file declared
/// what, and a later file that inherits a `timescale` is warned about.
#[test]
fn files_prepared_as_one_unit_share_directives_and_modules() {
    let files = Sources::new();
    let defs = files.write("defs.v", "`timescale 10ns/1ns\n`define LEVEL 1'b1\n");
    let leaf = files.write(
        "leaf.v",
        "module leaf(y); output y; reg y; initial #1 y = `LEVEL; endmodule\n",
    );
    let top = files.write(
        "top.v",
        "`timescale 1ns/1ps\nmodule top(q); output q; wire q; leaf u1(.y(q)); endmodule\n",
    );
    let compiler = VerilogACompiler::new(CompilerOptions {
        enable_ams: true,
        ..CompilerOptions::default()
    });
    let prepared = compiler
        .prepare_unit_runtime_source_with_diagnostics(
            &[&defs, &leaf, &top],
            SourceProviderLimits::UNBOUNDED,
            &NoPipelineControl,
        )
        .unwrap();
    let declared: Vec<(&std::path::Path, Vec<&str>)> = prepared
        .unit_files()
        .iter()
        .map(|file| {
            (
                file.path.as_path(),
                file.modules.iter().map(|module| module.as_str()).collect(),
            )
        })
        .collect();
    assert_eq!(
        declared,
        [
            (defs.as_path(), vec![]),
            (leaf.as_path(), vec!["leaf"]),
            (top.as_path(), vec!["top"]),
        ]
    );
    let inherited: Vec<_> = prepared
        .diagnostics()
        .iter()
        .filter(|diagnostic| diagnostic.code == "VA-UNIT-TIMESCALE-INHERITED")
        .collect();
    assert_eq!(inherited.len(), 1, "only leaf.v inherits: {inherited:?}");
    assert!(
        inherited[0].message.contains("'leaf'")
            && inherited[0].message.contains("10ns/1ns")
            && inherited[0].message.contains("defs.v"),
        "{}",
        inherited[0].message
    );
    // top's child comes from another file; leaf's delay is in the inherited
    // 10 ns unit, top's in its own 1 ns.
    let built = prepared.compile_runtime(Some("top")).unwrap();
    assert!(built.canonical_ir.digital.has_executable_content());

    let twice = files.write(
        "twice.v",
        "module leaf(y); output y; reg y; initial y = 1'b0; endmodule\n",
    );
    // defs.v leads the unit: leaf.v uses its `LEVEL, and an undefined macro
    // is refused before module selection is reached.
    let error = compiler
        .prepare_unit_runtime_source_with_diagnostics(
            &[&defs, &leaf, &twice],
            SourceProviderLimits::UNBOUNDED,
            &NoPipelineControl,
        )
        .unwrap_err();
    let rspice_veriloga::ProviderCompileError::Compile {
        source: rspice_veriloga::CompileError::ModuleSelection(message),
        diagnostics,
    } = error
    else {
        panic!("a module two files declare is a module-selection refusal: {error}");
    };
    assert!(
        message.contains("'leaf'") && message.contains("leaf.v") && message.contains("twice.v"),
        "{message}"
    );
    assert!(
        diagnostics[0]
            .path
            .as_deref()
            .is_some_and(|path| path.ends_with("twice.v")),
        "{diagnostics:?}"
    );
    assert_eq!(diagnostics[0].line, Some(1));
}

/// A replay compiles the expanded text its artifact retained, not the
/// documents that text was expanded from, and still places each process and
/// system call on the file and line it was written on: the replayed plan's
/// diagnostics and `%l` read the original's lines, and its identity is the
/// original's.
#[test]
fn a_replay_places_processes_and_system_calls_where_they_were_written() {
    use rspice_veriloga::canonical_ir::digital::{CanonicalDigitalPlan, DigitalSourceLine};

    let files = Sources::new();
    // The included lines put the design's sites further down the expanded
    // text than they are in their own file.
    files.write("spacer.vams", "module spacer;\n  wire unused;\nendmodule\n");
    let root = files.write(
        "design.vams",
        "`include \"spacer.vams\"\n\
         module inv(input wire a, output wire y);\n\
         \x20 assign y = ~a;\n\
         endmodule\n\
         module top(p);\n\
         \x20 inout p; electrical p;\n\
         \x20 reg a;\n\
         \x20 wire y;\n\
         \x20 inv u(.a(a), .y(y));\n\
         \x20 initial begin\n\
         \x20   a = 0;\n\
         \x20   $display(\"y=%b\", y);\n\
         \x20 end\n\
         \x20 analog V(p) <+ 0;\n\
         endmodule\n",
    );
    let compiler = VerilogACompiler::new(CompilerOptions {
        enable_ams: true,
        ..Default::default()
    });
    let original = prepare(&compiler, &root)
        .unwrap()
        .compile_runtime(Some("top"))
        .unwrap();
    let replay = compiler
        .prepare_artifact_runtime_source(&original.canonical_ir, &NoPipelineControl)
        .unwrap()
        .compile_runtime(None)
        .unwrap();
    let placed = |plan: &CanonicalDigitalPlan| {
        let line = |origin: Option<&DigitalSourceLine>| {
            let origin = origin.expect("every site of the compiled document is placed");
            assert!(origin.file.ends_with("design.vams"), "{origin:?}");
            origin.line
        };
        let mut processes: Vec<u32> = plan
            .processes
            .iter()
            .map(|process| line(process.origin.as_ref()))
            .collect();
        processes.sort_unstable();
        let calls: Vec<u32> = plan
            .system_calls
            .iter()
            .map(|call| line(call.origin.as_ref()))
            .collect();
        (processes, calls)
    };
    let (original, replay) = (&original.canonical_ir.digital, &replay.canonical_ir.digital);
    assert_eq!(placed(original), (vec![3, 10], vec![12]));
    assert_eq!(
        replay
            .system_calls
            .iter()
            .map(|call| &call.origin)
            .collect::<Vec<_>>(),
        original
            .system_calls
            .iter()
            .map(|call| &call.origin)
            .collect::<Vec<_>>(),
        "a replayed system call keeps the line `%l` prints"
    );
    assert_eq!(placed(replay), placed(original));
    assert_eq!(replay.content_identity, original.content_identity);
}

/// An analog read of a discrete value is placed on the file and line it is
/// written on, and a replay or a specialization of the artifact keeps that
/// place: a refusal of a read that found `x` names the author's line, not a
/// line of the retained expanded text, which the included header shifts.
#[test]
fn a_replay_places_analog_reads_of_discrete_values_where_they_were_written() {
    use rspice_veriloga::canonical_ir::CanonicalIrArtifact;

    let files = Sources::new();
    let root = files.write(
        "reads.vams",
        "`include \"disciplines.vams\"\n\
         module reads(a, b);\n\
         \x20 output a, b; electrical a, b;\n\
         \x20 parameter real G = 1.0;\n\
         \x20 reg d; reg [3:0] v;\n\
         \x20 initial begin d = 0; v = 4'd5; end\n\
         \x20 analog begin\n\
         \x20   V(a) <+ G * (d ? 1.0 : 0.0);\n\
         \x20   V(b) <+ v;\n\
         \x20 end\n\
         endmodule\n",
    );
    let compiler = VerilogACompiler::new(CompilerOptions {
        enable_ams: true,
        ..Default::default()
    });
    let placed = |artifact: &CanonicalIrArtifact| {
        artifact
            .hir
            .discrete_reads
            .iter()
            .map(|read| {
                assert!(read.origin.file.ends_with("reads.vams"), "{read:?}");
                (read.signal.to_string(), read.origin.line)
            })
            .collect::<Vec<_>>()
    };
    let original = prepare(&compiler, &root)
        .unwrap()
        .compile_runtime(None)
        .unwrap()
        .canonical_ir;
    assert_eq!(
        placed(&original),
        [("d".to_string(), 8), ("v".to_string(), 9)]
    );
    let replay = compiler
        .prepare_artifact_runtime_source(&original, &NoPipelineControl)
        .unwrap()
        .compile_runtime(None)
        .unwrap()
        .canonical_ir;
    assert_eq!(replay.hir.discrete_reads, original.hir.discrete_reads);
    let specialized = compiler
        .specialize_mixed_runtime_typed(
            &original,
            &[("G", rspice_veriloga::ScalarParameterValue::Real(2.0))],
            &NoPipelineControl,
        )
        .unwrap()
        .canonical_ir;
    assert_eq!(specialized.hir.discrete_reads, original.hir.discrete_reads);
}

/// A signal declared in an `` `include ``d file is placed on that file's
/// line, not on the line of the expanded text, and a replay of the artifact
/// places it there too.
#[test]
fn a_signal_is_placed_on_the_line_of_the_included_file_that_declares_it() {
    use rspice_veriloga::canonical_ir::digital::CanonicalDigitalPlan;

    let files = Sources::new();
    files.write("spacer.vams", "module spacer;\n  wire unused;\nendmodule\n");
    files.write(
        "body.vams",
        "module inv(input wire a, output wire y);\n\
         \x20 assign y = ~a;\n\
         endmodule\n\
         module top(p);\n\
         \x20 inout p; electrical p;\n\
         \x20 reg a;\n\
         \x20 wire y;\n\
         \x20 inv u(.a(a), .y(y));\n\
         \x20 initial a = 0;\n\
         \x20 analog V(p) <+ 0;\n\
         endmodule\n",
    );
    let root = files.write(
        "design.vams",
        "`include \"spacer.vams\"\n`include \"body.vams\"\n",
    );
    let compiler = VerilogACompiler::new(CompilerOptions {
        enable_ams: true,
        ..Default::default()
    });
    let original = prepare(&compiler, &root)
        .unwrap()
        .compile_runtime(Some("top"))
        .unwrap();
    let replay = compiler
        .prepare_artifact_runtime_source(&original.canonical_ir, &NoPipelineControl)
        .unwrap()
        .compile_runtime(None)
        .unwrap();
    let declared = |plan: &CanonicalDigitalPlan, name: &str| {
        let signal = plan
            .signals
            .iter()
            .find(|signal| signal.name == name)
            .unwrap_or_else(|| panic!("no signal {name}"));
        let origin = signal.origin.as_ref().expect("a declaration is placed");
        assert!(origin.file.ends_with("body.vams"), "{origin:?}");
        origin.line
    };
    for plan in [&original.canonical_ir.digital, &replay.canonical_ir.digital] {
        assert_eq!(declared(plan, "a"), 6);
        assert_eq!(declared(plan, "y"), 7);
    }
    let origins = |plan: &CanonicalDigitalPlan| {
        plan.signals
            .iter()
            .map(|signal| signal.origin.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        origins(&replay.canonical_ir.digital),
        origins(&original.canonical_ir.digital)
    );
    assert_eq!(
        replay.canonical_ir.digital.content_identity,
        original.canonical_ir.digital.content_identity
    );
}

#[test]
fn standalone_connect_library_is_prepared_without_a_device_module() {
    let files = Sources::new();
    let root = files.write(
        "connections.vams",
        &rspice_veriloga::connect::library::builtin_connect_library_source(),
    );
    let compiler = VerilogACompiler::new(CompilerOptions {
        enable_ams: true,
        ..Default::default()
    });
    let prepared = prepare(&compiler, &root).unwrap();
    assert_eq!(prepared.module_names().count(), 0);
    let specification = prepared.connect_specification();
    assert!(!specification.declares_module);
    assert_eq!(specification.rules.insertions().len(), 3);
    assert!(prepared.compile_runtime(None).is_err());
}

#[test]
fn named_connection_configurations_preserve_alternatives_and_reject_duplicate_declarations() {
    let files = Sources::new();
    let mut source = rspice_veriloga::connect::library::BUILTIN_CONNECT_MODULES
        .iter()
        .map(|(_, body)| *body)
        .collect::<String>();
    source.push_str("\nconnectrules Low; connect d2a #(.vsup(1.0)); endconnectrules\nconnectrules High; connect d2a #(.vsup(5.0)); endconnectrules\nconnectrules Empty; endconnectrules\n");
    let root = files.write("alternatives.vams", &source);
    let compiler = VerilogACompiler::default();
    let specification = prepare(&compiler, &root).unwrap().connect_specification();
    assert_eq!(
        specification
            .rules
            .blocks()
            .iter()
            .map(|block| block.name.as_str())
            .collect::<Vec<_>>(),
        ["Low", "High", "Empty"]
    );
    for (name, supply) in [("Low", 1.0), ("High", 5.0)] {
        let selected = specification.rules.select_block(name).unwrap();
        assert_eq!(selected.blocks().len(), 1);
        assert_eq!(selected.insertions().len(), 1);
        let rule = selected
            .select(
                "electrical",
                "logic",
                rspice_veriloga::connect::ConnectDirection::DiscreteToAnalog,
            )
            .unwrap();
        assert_eq!(rule.numeric_parameters().unwrap()[0].1, supply);
    }
    assert!(
        specification
            .rules
            .select_block("Empty")
            .unwrap()
            .insertions()
            .is_empty()
    );
    assert!(specification.rules.select_block("low").is_err());
    for (duplicate, expected) in [
        ("connectrules Low; endconnectrules", "connectrules 'Low'"),
        (
            rspice_veriloga::connect::library::BUILTIN_CONNECT_MODULES[0].1,
            "connectmodule 'a2d'",
        ),
    ] {
        files.write("alternatives.vams", &format!("{source}\n{duplicate}\n"));
        let error = prepare(&compiler, &root).unwrap_err().to_string();
        assert!(
            error.contains(expected) && error.contains("more than once"),
            "{error}"
        );
    }
}

#[derive(Default)]
struct PreparationObserver {
    cancelled: std::sync::atomic::AtomicBool,
    phases: std::sync::Mutex<Vec<rspice_veriloga::PipelinePhase>>,
    cancel_at: Option<rspice_veriloga::PipelinePhase>,
}
impl rspice_veriloga::PipelineControl for PreparationObserver {
    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
    fn phase_completed(
        &self,
        timing: rspice_veriloga::PhaseTiming,
        _: &rspice_veriloga::PipelineMetrics,
    ) {
        self.phases.lock().unwrap().push(timing.phase);
        if self.cancel_at == Some(timing.phase) {
            self.cancelled.store(true, Ordering::SeqCst);
        }
    }
}

#[test]
fn prepared_virtual_source_shares_front_end_and_transports_standalone_connections() {
    use rspice_veriloga::{
        ConnectionLibraryArtifact, PipelinePhase, RuntimeQualificationOptions,
        VirtualCompileLimits, VirtualSourceBundle, VirtualSourceFile,
    };
    let files = Sources::new();
    let rules = rspice_veriloga::connect::library::builtin_connect_library_source();
    let root = files.write("rules.vams", &rules);
    let compiler = VerilogACompiler::new(CompilerOptions {
        enable_ams: true,
        ..Default::default()
    });
    let file_artifact = prepare(&compiler, &root)
        .unwrap()
        .connection_artifact()
        .unwrap();
    let connection_bundle =
        VirtualSourceBundle::new("rules.vams", [VirtualSourceFile::new("rules.vams", &rules)])
            .unwrap();
    let standalone = compiler
        .prepare_virtual_runtime_source(&connection_bundle, VirtualCompileLimits::default())
        .unwrap();
    assert!(standalone.is_connect_library());
    assert_eq!(standalone.module_names().count(), 0);
    let artifact = standalone.connection_artifact().unwrap();
    assert_eq!(artifact, file_artifact);
    let packet = serde_json::to_value(&artifact).unwrap();
    let transported: ConnectionLibraryArtifact = serde_json::from_value(packet.clone()).unwrap();
    assert_eq!(
        transported
            .connect_specification()
            .unwrap()
            .rules
            .insertions()
            .len(),
        3
    );
    for field in ["source_package", "preprocessed_source", "schema_version"] {
        let mut altered = packet.clone();
        altered[field] = if field == "schema_version" {
            serde_json::json!(999)
        } else {
            serde_json::json!("altered")
        };
        let altered: ConnectionLibraryArtifact = serde_json::from_value(altered).unwrap();
        assert!(altered.validate_integrity().is_err(), "{field}");
    }
    let mut missing = packet;
    missing.as_object_mut().unwrap().remove("identity");
    assert!(serde_json::from_value::<ConnectionLibraryArtifact>(missing).is_err());

    let modules = "`include \"rules.vams\"\nmodule first(p,n); inout p,n; electrical p,n; analog I(p,n)<+V(p,n); endmodule\nmodule second(p,n); inout p,n; electrical p,n; analog I(p,n)<+2*V(p,n); endmodule\n";
    let bundle = VirtualSourceBundle::new(
        "models.vams",
        [
            VirtualSourceFile::new("models.vams", modules),
            VirtualSourceFile::new("rules.vams", rules),
        ],
    )
    .unwrap();
    let observer = PreparationObserver::default();
    let prepared = compiler
        .prepare_virtual_runtime_source_with_control(
            &bundle,
            VirtualCompileLimits::default(),
            &observer,
        )
        .unwrap();
    assert_eq!(
        prepared.module_names().collect::<Vec<_>>(),
        ["first", "second"]
    );
    for name in ["first", "second"] {
        let compiled = prepared
            .compile_runtime_with_qualifications_and_control(
                name,
                RuntimeQualificationOptions::NONE,
                &observer,
            )
            .unwrap();
        compiled.validate_integrity().unwrap();
        assert_eq!(
            compiled
                .runtime
                .canonical_ir
                .metadata
                .source_identity
                .as_str(),
            prepared.connect_specification().source_identity
        );
        assert_eq!(compiled.dependency_closure, prepared.dependency_closure());
        assert_eq!(compiled.include_graph, prepared.include_graph());
    }
    // Compiler work is actually shared, rather than merely relabelled in metrics.
    let observed = observer.phases.lock().unwrap();
    for phase in [
        PipelinePhase::Preprocess,
        PipelinePhase::Lex,
        PipelinePhase::Parse,
        PipelinePhase::Semantic,
    ] {
        assert_eq!(
            observed.iter().filter(|&&seen| seen == phase).count(),
            1,
            "{phase}"
        );
    }
    drop(observed);
    observer.cancelled.store(true, Ordering::SeqCst);
    let error = prepared
        .compile_runtime_with_qualifications_and_control(
            "first",
            RuntimeQualificationOptions::NONE,
            &observer,
        )
        .unwrap_err();
    assert!(matches!(
        error.error,
        rspice_veriloga::CompileError::Cancelled(_)
    ));
    let error = compiler
        .prepare_virtual_runtime_source_with_control(
            &bundle,
            VirtualCompileLimits::default(),
            &observer,
        )
        .unwrap_err();
    assert!(matches!(
        error.error,
        rspice_veriloga::CompileError::Cancelled(_)
    ));
    let late_cancel = PreparationObserver {
        cancel_at: Some(PipelinePhase::Semantic),
        ..Default::default()
    };
    let error = compiler
        .prepare_virtual_runtime_source_with_control(
            &bundle,
            VirtualCompileLimits::default(),
            &late_cancel,
        )
        .unwrap_err();
    assert!(matches!(
        error.error,
        rspice_veriloga::CompileError::Cancelled(_)
    ));
}

/// An analog task's origin and a located byte of the prepared text name
/// their file as every diagnostic does: without the Windows verbatim prefix
/// that reading through `canonicalize` adds (`\\?\C:\...`). An analog
/// `$warning` printed "$warning at 0 s (\\?\C:\...\warn.va:5, x1)".
#[test]
fn analog_task_origins_and_located_bytes_drop_the_verbatim_prefix() {
    let mut files = Sources::new();
    files.0 = files.0.canonicalize().unwrap();
    let root = files.write(
        "tasks.va",
        "`include \"disciplines.vams\"\nmodule tasks(p);\ninout p; electrical p;\nanalog begin\n \
         @(initial_step) $warning(\"hi\");\n I(p) <+ V(p);\nend\nendmodule\n",
    );
    let prepared = prepare(&VerilogACompiler::new(CompilerOptions::default()), &root).unwrap();
    let runtime = prepared.compile_runtime(None).unwrap();
    let origin = runtime
        .model
        .analog_task_origins
        .first()
        .expect("the $warning is located");
    assert_eq!(origin.line, 5);
    assert!(!origin.file.starts_with(r"\\?\"), "{}", origin.file);
    assert!(origin.file.ends_with("tasks.va"), "{}", origin.file);
    let offset = prepared.preprocessed_source().find("I(p)").unwrap();
    let (file, line, _) = prepared.source_location(offset).unwrap();
    assert!(!file.starts_with(r"\\?\"), "{file}");
    assert_eq!(line, 6);
}
