//! The production generator, public device probe and x64 oracles must agree
//! on source, module *and* variant. Keep only metadata here. Callers compile
//! one selected model at a time, retaining no compiled models in the catalog.

use super::va::canonical_ir::CanonicalIrArtifact;
use super::va::rust_backend::{
    GeneratedBuiltinManifest, RustDeviceNames, discover_veriloga_sources,
    parse_generated_builtin_manifest,
};
use super::va::{CompiledRuntimeFile, CompilerOptions, NoPipelineControl, VerilogACompiler};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Count source/module pairs, including multiple releases with the same module name.
/// Pin the count independently so a truncated tree and catalog cannot agree silently.
pub(crate) const SHIPPED_CENSUS_MODELS: usize = 60;

pub(super) fn shipped_manifest() -> Result<GeneratedBuiltinManifest, String> {
    let manifest_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("rspice-veriloga-models")
        .join("manifest.txt");
    let manifest_text = std::fs::read_to_string(&manifest_path)
        .map_err(|error| format!("read {}: {error}", manifest_path.display()))?;
    parse_generated_builtin_manifest(&manifest_text)
        .ok_or_else(|| format!("parse {}", manifest_path.display()))
}

/// The model tree the censuses compile.
pub(crate) fn shipped_model_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("models")
        .join("veriloga")
}

// Package suffix, declared module, stable local filter name, terminal voltages
// in published port order. Thermal and substrate ports are explicit. Keep
// the established aliases even for models with multiple published releases.
#[rustfmt::skip]
const FIXTURES: [(&str, &str, &str, &[f64]); SHIPPED_CENSUS_MODELS] = [
    ("angelov",              "angelov",       "angelov",        &[0.1, 0.3, 0.0]),
    ("angelov-gan",          "angelov_gan",   "angelov_gan",    &[0.1, 0.3, 0.0, 0.0, 0.0]),
    ("asmesd",               "asmesd",        "asmesd",         &[0.2, 0.8, 0.0, 0.0]),
    ("asmesd-dio",           "asmesd_dio",    "asmesd_dio",     &[0.7, 0.0, 0.0]),
    ("asmhemt",              "asmhemt",       "asmhemt",        &[0.1, 0.3, 0.0, 0.0, 0.0]),
    ("bjt504tva",            "bjt504tva",     "bjt504tva",      &[0.2, 0.8, 0.0, 0.0, 0.0]),
    ("bjt504va",             "bjt504va",      "mextram504",     &[0.2, 0.8, 0.0, 0.0]),
    ("bjt505-va",            "bjt505_va",     "bjt505_va",      &[0.2, 0.8, 0.0, 0.0]),
    ("bjt505t-va",           "bjt505t_va",    "bjt505t_va",     &[0.2, 0.8, 0.0, 0.0, 0.0]),
    ("bjtd504tva",           "bjtd504tva",    "bjtd504tva",     &[0.2, 0.8, 0.0, 0.0]),
    ("bjtd504va",            "bjtd504va",     "bjtd504va",      &[0.2, 0.8, 0.0]),
    ("bjtd505-va",           "bjtd505_va",    "bjtd505_va",     &[0.2, 0.8, 0.0]),
    ("bjtd505t-va",          "bjtd505t_va",   "bjtd505t_va",    &[0.2, 0.8, 0.0, 0.0]),
    ("bsimbulk",             "bsimbulk",      "bsimbulk",       &[0.05, 0.7, 0.0, 0.0, 0.0]),
    ("bsimcmg-va",           "bsimcmg_va",    "bsimcmg",        &[0.05, 0.7, 0.0, 0.0, 0.0]),
    ("bsimcmg107",           "bsimcmg",       "bsimcmg107",     &[0.05, 0.7, 0.0, 0.0]),
    ("bsimcmg108",           "bsimcmg",       "bsimcmg108",     &[0.05, 0.7, 0.0, 0.0]),
    ("bsimcmg110",           "bsimcmg",       "bsimcmg110",     &[0.05, 0.7, 0.0, 0.0, 0.0]),
    ("bsimcmg111",           "bsimcmg_va",    "bsimcmg111",     &[0.05, 0.7, 0.0, 0.0, 0.0]),
    ("bsimimg",              "bsimimg",       "bsimimg",        &[0.15, 0.7, 0.05, -0.05, 0.01]),
    ("bsimsoi-18c250bc",     "bsimsoi",       "bsimsoi47",      &[0.05, 0.7, 0.0, 0.0, 0.0, 0.0, 0.0]),
    ("bsimsoi-e2aff994",     "bsimsoi",       "bsimsoi100",     &[0.05, 0.7, 0.0, 0.0, 0.0, 0.0]),
    ("bsimsoi-va",           "bsimsoi_va",    "bsimsoi461",     &[0.05, 0.7, 0.0, 0.0]),
    ("diode-cmc",            "DIODE_CMC",     "diode_cmc",      &[0.7, 0.0]),
    ("ekv-va",               "ekv_va",        "ekv26",          &[0.8, 0.7, 0.0, 0.0]),
    ("ekv3-rf",              "ekv3_rf",       "ekv3_rf",        &[0.05, 0.7, 0.0, 0.0]),
    ("epfl-hemt-10a",        "EPFL_HEMT_10a", "epfl_hemt_10a",  &[0.1, 0.3, 0.0, 0.0, 0.0]),
    ("hicuml0va",            "hicumL0va",     "hicuml0",        &[0.2, 0.8, 0.0, 0.0, 0.0]),
    ("hicuml2va",            "hicumL2va",     "hicuml2",        &[0.2, 0.8, 0.0, 0.0, 0.0]),
    ("hisimhv-n4-va",        "hisimhv_n4_va", "hisimhv_n4_va",  &[0.05, 0.7, 0.0, 0.0]),
    ("hisimhv-n5-va",        "hisimhv_n5_va", "hisimhv_n5_va",  &[0.05, 0.7, 0.0, 0.0, 0.0]),
    ("hisimhv-va",           "hisimhv_va",    "hisimhv",        &[0.05, 0.7, 0.0, 0.0, 0.0, 0.0]),
    ("hisimsoi-va-242bc21d", "hisimsoi_va",   "hisimsoi_n4",    &[0.05, 0.7, 0.0, 0.0]),
    ("hisimsoi-va-38074d06", "hisimsoi_va",   "hisimsoi_n5",    &[0.05, 0.7, 0.0, 0.0, 0.0]),
    ("hisimsoi-va-5be18005", "hisimsoi_va",   "hisimsoi",       &[0.05, 0.7, 0.0, 0.0, 0.0, 0.0]),
    ("hisimsotb-va",         "hisimsotb_va",  "hisimsotb_va",   &[0.05, 0.7, 0.0, 0.0]),
    ("juncap200",            "JUNCAP200",     "juncap200",      &[0.2, 0.0]),
    ("l-utsoi-485e0ac9",     "l_utsoi",       "l_utsoi102_nqs", &[0.05, 0.7, 0.0, 0.0, 0.0]),
    ("l-utsoi-832ce87d",     "l_utsoi",       "l_utsoi102",     &[0.05, 0.7, 0.0, 0.0, 0.0]),
    ("mosvar",               "mosvar",        "mosvar",         &[0.7, 0.0, 0.0]),
    ("mvsg-cmc",             "mvsg_cmc",      "mvsg_cmc",       &[0.1, 0.3, 0.0, 0.0, 0.0]),
    ("psp102bva",            "PSP102BVA",     "psp102b",        &[0.05, 0.7, 0.0, 0.0]),
    ("psp102eva",            "PSP102EVA",     "psp102e",        &[0.05, 0.7, 0.0, 0.0]),
    ("psp102va",             "PSP102VA",      "psp102",         &[0.05, 0.7, 0.0, 0.0]),
    ("psp103tva",            "PSP103TVA",     "psp103t",        &[0.05, 0.7, 0.0, 0.0, 0.0]),
    ("psp103va",             "PSP103VA",      "psp103",         &[0.05, 0.7, 0.0, 0.0]),
    ("psp104tva",            "PSP104TVA",     "psp104t",        &[0.05, 0.7, 0.0, 0.0, 0.0]),
    ("psp104va",             "PSP104VA",      "psp104",         &[0.05, 0.7, 0.0, 0.0]),
    ("pspnqs102bva",         "PSPNQS102BVA",  "psp102b_nqs",    &[0.05, 0.7, 0.0, 0.0]),
    ("pspnqs102eva",         "PSPNQS102EVA",  "psp102e_nqs",    &[0.05, 0.7, 0.0, 0.0]),
    ("pspnqs102va",          "PSPNQS102VA",   "psp102_nqs",     &[0.05, 0.7, 0.0, 0.0]),
    ("pspnqs103va",          "PSPNQS103VA",   "psp103_nqs",     &[0.05, 0.7, 0.0, 0.0]),
    ("pspnqs104va",          "PSPNQS104VA",   "psp104_nqs",     &[0.05, 0.7, 0.0, 0.0]),
    ("r2-cmc",               "r2_cmc",        "r2_cmc",         &[0.1, 0.0]),
    ("r2-et-cmc",            "r2_et_cmc",     "r2_et_cmc",      &[0.1, 0.0, 0.0]),
    ("r3-cmc",               "r3_cmc",        "r3_cmc",         &[0.1, 0.0, 0.0, 0.0]),
    ("vbic-4t-et-cf",        "vbic_4T_et_cf", "vbic_4t_et_cf",  &[0.2, 0.75, 0.0, 0.0, 0.0]),
    ("vbic13",               "vbic13",        "vbic13",         &[0.2, 0.75, 0.0]),
    ("vbic13-3t-et",         "vbic13_3t_et",  "vbic13_3t_et",   &[0.2, 0.75, 0.0, 0.0]),
    ("vbic13-4t",            "vbic13_4t",     "vbic13_4t",      &[0.2, 0.75, 0.0, 0.0]),
];

pub(crate) struct ShippedModel {
    pub name: &'static str,
    pub path: PathBuf,
    pub module: String,
    pub defines: Vec<(String, Option<String>)>,
    pub undefines: Vec<String>,
    pub bias: &'static [f64],
    package: String,
    variant: String,
}

pub(crate) fn shipped_catalog() -> Vec<ShippedModel> {
    catalog(shipped_manifest().expect("read shipped manifest"))
}

fn catalog(manifest: GeneratedBuiltinManifest) -> Vec<ShippedModel> {
    let mut fixtures = BTreeMap::new();
    let mut names = BTreeSet::new();
    for (slug, module, name, bias) in FIXTURES {
        assert!(
            names.insert(name.to_ascii_lowercase()),
            "duplicate alias {name}"
        );
        assert!(
            bias.iter().all(|v| v.is_finite()) && bias.iter().any(|&v| v != 0.0),
            "missing finite nonzero terminal bias for {name}"
        );
        let package = format!("rspice-veriloga-model-{slug}");
        assert!(
            fixtures.insert(package, (module, name, bias)).is_none(),
            "duplicate fixture {slug}"
        );
    }
    let mut devices = BTreeMap::new();
    for device in manifest.devices {
        let package = &device.package_name;
        let (module, name, bias) = fixtures
            .remove(package)
            .unwrap_or_else(|| panic!("duplicate or unknown shipped package {package}"));
        assert_eq!(device.module_name, module, "wrong module for {package}");
        assert_eq!(
            format!("rspice-{}", device.feature_name),
            *package,
            "wrong feature for {package}"
        );
        // Variants sharing a published name use the namespace as a suffix.
        let variant = device.folder_name.rsplit("__").next().unwrap();
        if let Some((_, suffix)) = package.rsplit_once('-')
            && suffix.len() == 8
            && suffix.bytes().all(|ch| ch.is_ascii_hexdigit())
        {
            assert_eq!(variant, suffix, "wrong variant for {package}");
        }
        assert!(
            devices
                .insert(device.folder_name.clone(), (device, name, bias))
                .is_none(),
            "duplicate namespace for {module}"
        );
    }
    assert!(
        fixtures.is_empty(),
        "missing packages: {:?}",
        fixtures.keys()
    );

    let sources = discover_veriloga_sources(shipped_model_root())
        .expect("discover shipped Verilog-A sources");
    let mut models = Vec::with_capacity(SHIPPED_CENSUS_MODELS);
    for source in sources {
        let profile = &source.compile_profile;
        for module in source.modules {
            let namespace = profile.namespaces.get(&module).unwrap_or_else(|| {
                panic!(
                    "missing published namespace for {}::{module}",
                    source.path.display()
                )
            });
            let folder =
                RustDeviceNames::new(&source.path.to_string_lossy(), &module, namespace).folder;
            let (device, name, bias) = devices.remove(&folder).unwrap_or_else(|| {
                panic!(
                    "duplicate or uncatalogued source {}::{module} ({folder})",
                    source.path.display()
                )
            });
            let package = device.package_name;
            assert_eq!(
                module, device.module_name,
                "wrong source module for {package}"
            );
            assert_eq!(
                profile.public_names.get(&module).unwrap_or(&module),
                &device.public_model_name,
                "wrong public name for {package}"
            );
            models.push(ShippedModel {
                name,
                path: source.path.clone(),
                module,
                package,
                variant: folder,
                bias,
                defines: profile.defines.clone(),
                undefines: profile.undefines.clone(),
            });
        }
    }
    assert!(devices.is_empty(), "missing sources: {:?}", devices.keys());
    assert_eq!(models.len(), SHIPPED_CENSUS_MODELS);
    models
}

impl ShippedModel {
    /// Some devices default to zero charge. Exercise a known capacitor or
    /// thermal capacitance and keep the unmodified public DC/zero-C checks.
    pub(crate) fn charge_control(&self, ir: &CanonicalIrArtifact) -> Option<ChargeControl> {
        const CAP: f64 = 1e-15;
        let internal = |name: &str| {
            self.bias.len()
                + ir.mir
                    .nodes
                    .iter()
                    .filter(|n| !n.is_external)
                    .position(|n| n.name == name)
                    .unwrap_or_else(|| panic!("{}: missing internal node {name}", self.name))
        };
        let pair = |a, b| vec![(a, a, CAP), (a, b, -CAP), (b, a, -CAP), (b, b, CAP)];
        let parameters: &'static [(&str, f64)];
        let mut expected = match self.name {
            "r2_et_cmc" => {
                parameters = &[("cth0", CAP)];
                vec![(2, 2, CAP)] // thermal node to ground
            }
            "r3_cmc" => {
                parameters = &[("a1", 1e-12), ("ca", CAP)];
                pair(1, internal("i1")) // one square micrometre
            }
            "vbic13" | "vbic13_3t_et" | "vbic13_4t" | "vbic_4t_et_cf" => {
                parameters = if self.name == "vbic_4t_et_cf" {
                    &[("CBEO", CAP)]
                } else {
                    &[("cbeo", CAP)]
                };
                pair(1, 2) // base to emitter
            }
            "angelov" => {
                parameters = &[("Cds", CAP)];
                pair(internal("di"), internal("si"))
            }
            _ => return None,
        };
        expected.sort_unstable_by_key(|&(row, col, _)| (row, col));
        Some(ChargeControl {
            parameters,
            expected,
        })
    }

    pub(crate) fn check_reactive_count(&self, count: usize) {
        if self.name == "r2_cmc" {
            // The two-terminal resistor has no dynamic contribution.
            assert_eq!(count, 0, "r2_cmc: unexpected reactive entries");
        } else {
            assert!(count > 0, "{}: no reactive entries", self.name);
        }
    }

    pub(crate) fn compile(&self) -> CompiledRuntimeFile {
        let compiler = VerilogACompiler::new(CompilerOptions {
            defines: self.defines.clone(),
            undefines: self.undefines.clone(),
            ..CompilerOptions::default()
        });
        let runtime = compiler
            .compile_file_runtime_with_metadata_and_control(
                &self.path,
                Some(&self.module),
                &NoPipelineControl,
            )
            .unwrap_or_else(|error| {
                panic!("compile {}::{}: {error}", self.path.display(), self.module)
            });
        assert_eq!(
            runtime.model.num_terminals,
            self.bias.len(),
            "{}: stale terminal fixture",
            self.name
        );
        runtime
    }

    pub(crate) fn apply_bias(
        &self,
        ir: &CanonicalIrArtifact,
        terminals: &mut [f64],
        internal: &mut [f64],
    ) {
        terminals.copy_from_slice(self.bias);
        let mut nodes = ir.mir.nodes.iter().filter(|node| !node.is_external);
        for voltage in internal {
            let node = nodes
                .next()
                .expect("fewer canonical than runtime internal nodes");
            let terminal = match (
                self.module.as_str(),
                node.name.to_ascii_lowercase().as_str(),
            ) {
                ("bsimcmg" | "bsimcmg_va", "di" | "di1" | "di2") => 0,
                ("bsimcmg" | "bsimcmg_va", "si" | "si1") => 2,
                ("bsimcmg" | "bsimcmg_va", "ge" | "gi" | "gint" | "gints" | "gintd") => 1,
                ("bsimimg", "di") => 0,
                ("bsimimg", "si") => 2,
                ("bsimimg", "ge" | "gi") => 1,
                ("vbic13_4t", "cx" | "ci") => 0,
                ("vbic13_4t", "bx" | "bi" | "bp") => 1,
                ("vbic13_4t", "ei") => 2,
                ("vbic13_4t", "si") => 3,
                _ => continue,
            };
            *voltage = self.bias[terminal];
        }
        assert!(
            nodes.next().is_none(),
            "more canonical than runtime internal nodes"
        );
    }
}

pub(crate) struct ChargeControl {
    pub parameters: &'static [(&'static str, f64)],
    pub expected: Vec<(usize, usize, f64)>,
}

pub(crate) fn shipped_model_filter() -> Option<String> {
    let filter = match std::env::var("RSPICE_NATIVE_SHIPPED_MODEL_FILTER") {
        Ok(filter) => Some(filter),
        Err(std::env::VarError::NotPresent) => None,
        Err(error) => panic!("invalid RSPICE_NATIVE_SHIPPED_MODEL_FILTER: {error}"),
    };
    let ci = std::env::var_os("CI").is_some() || std::env::var_os("GITHUB_ACTIONS").is_some();
    require_local_filter(filter, ci)
}

fn require_local_filter(filter: Option<String>, ci: bool) -> Option<String> {
    assert!(
        !ci || filter.is_none(),
        "RSPICE_NATIVE_SHIPPED_MODEL_FILTER is for local development only"
    );
    filter
}

pub(crate) fn run(test: &str, qualify: fn(&ShippedModel) -> serde_json::Value) {
    let filter = shipped_model_filter();
    let cases = shipped_catalog();
    let names = cases.iter().map(|case| case.name).collect::<Vec<_>>();
    let selected = selected_shipped_indices(&names, filter.as_deref())
        .unwrap_or_else(|error| panic!("invalid RSPICE_NATIVE_SHIPPED_MODEL_FILTER: {error}"));
    census_record(serde_json::json!({
        "event": "inventory",
        "schema": "rspice-native-shipped-census",
        "schema_version": 1,
        "test": test,
        "architecture": std::env::consts::ARCH,
        "os": std::env::consts::OS,
        "required_feature": "native",
        "debug_assertions": cfg!(debug_assertions),
        "declared": names,
        "selected": selected.iter().map(|&index| names[index]).collect::<Vec<_>>(),
    }));
    let attempted = selected.len();
    let mut failures = Vec::new();
    for index in selected {
        let case = &cases[index];
        let name = case.name;
        census_record(serde_json::json!({
            "event": "started", "model": name, "source": case.path, "module": case.module,
            "package": case.package, "variant": case.variant, "terminal_bias": case.bias,
        }));
        // A failed row must not prevent the next model's qualification. Each
        // closure owns its compiler/device, so unwinding drops that row's state.
        // A process abort remains a failed, incomplete census (no summary).
        match std::panic::catch_unwind(|| qualify(case)) {
            Ok(report) => census_record(serde_json::json!({
                "event": "finished", "model": name, "status": "passed", "report": report,
            })),
            Err(payload) => {
                let error = payload
                    .downcast_ref::<String>()
                    .map(String::as_str)
                    .or_else(|| payload.downcast_ref::<&str>().copied())
                    .unwrap_or("non-string qualification panic");
                census_record(serde_json::json!({
                    "event": "finished", "model": name, "status": "failed", "error": error,
                }));
                failures.push(name);
            }
        }
    }
    census_record(serde_json::json!({
        "event": "summary", "test": test, "declared_count": cases.len(),
        "complete": attempted == SHIPPED_CENSUS_MODELS, "attempted": attempted,
        "passed": attempted - failures.len(), "failed": failures.len(),
        "failed_models": failures,
    }));
    assert!(
        failures.is_empty(),
        "shipped models failed qualification: {}",
        failures.join(", ")
    );
}

fn census_record(record: serde_json::Value) {
    eprintln!("NATIVE_SHIPPED_CENSUS={record}");
}

fn selected_shipped_indices(names: &[&str], filter: Option<&str>) -> Result<Vec<usize>, String> {
    let Some(filter) = filter else {
        return Ok((0..names.len()).collect());
    };
    let mut selected = Vec::new();
    for candidate in filter.split(',').map(str::trim) {
        if candidate.is_empty() {
            return Err("empty model name".into());
        }
        let index = names
            .iter()
            .position(|name| candidate.eq_ignore_ascii_case(name))
            .ok_or_else(|| {
                format!(
                    "unknown model '{candidate}'; expected one of {}",
                    names.join(", ")
                )
            })?;
        if selected.contains(&index) {
            return Err(format!("duplicate model '{}'", names[index]));
        }
        selected.push(index);
    }
    // A filter narrows the declared corpus without changing its execution order.
    selected.sort_unstable();
    Ok(selected)
}

#[test]
fn shipped_filter_is_local_only() {
    assert_eq!(require_local_filter(None, true), None);
    assert_eq!(
        require_local_filter(Some("r3_cmc".into()), false).as_deref(),
        Some("r3_cmc")
    );
    for filter in ["r3_cmc", ""] {
        assert!(
            std::panic::catch_unwind(|| require_local_filter(Some(filter.into()), true)).is_err()
        );
    }
}

#[test]
fn shipped_filter_preserves_the_declared_census_order() {
    let names = ["juncap200", "r3_cmc", "vbic13_4t"];
    assert_eq!(selected_shipped_indices(&names, None).unwrap(), [0, 1, 2]);
    assert_eq!(
        selected_shipped_indices(&names, Some(" VBIC13_4T , R3_CMC ")).unwrap(),
        [1, 2]
    );
}

#[test]
fn shipped_filter_rejects_empty_unknown_and_duplicate_requests() {
    let names = ["juncap200", "r3_cmc", "vbic13_4t"];
    for filter in ["", " ", ",", "r3_cmc,", ",r3_cmc"] {
        assert_eq!(
            selected_shipped_indices(&names, Some(filter)).unwrap_err(),
            "empty model name"
        );
    }
    for filter in ["missing", "r3_cmc,missing"] {
        let error = selected_shipped_indices(&names, Some(filter)).unwrap_err();
        assert!(error.contains("unknown model 'missing'"), "{error}");
    }
    assert_eq!(
        selected_shipped_indices(&names, Some("r3_cmc,R3_CMC")).unwrap_err(),
        "duplicate model 'r3_cmc'"
    );
}

#[test]
fn shipped_census_matches_the_generated_catalog() {
    let models = shipped_catalog();
    assert_eq!(models.len(), SHIPPED_CENSUS_MODELS);
    let package = |name| &models.iter().find(|m| m.name == name).unwrap().package;
    assert_eq!(
        package("bsimsoi47"),
        "rspice-veriloga-model-bsimsoi-18c250bc"
    );
    assert_eq!(
        package("bsimsoi100"),
        "rspice-veriloga-model-bsimsoi-e2aff994"
    );
    assert_eq!(package("bsimcmg"), "rspice-veriloga-model-bsimcmg-va");
}

#[test]
fn shipped_census_rejects_missing_duplicate_and_swapped_variants() {
    let mut missing = shipped_manifest().unwrap();
    missing.devices.pop();
    assert!(std::panic::catch_unwind(|| catalog(missing)).is_err());
    let mut duplicate = shipped_manifest().unwrap();
    duplicate.devices[0] = duplicate.devices[1].clone();
    assert!(std::panic::catch_unwind(|| catalog(duplicate)).is_err());
    let mut swapped = shipped_manifest().unwrap();
    let mut releases = swapped
        .devices
        .iter_mut()
        .filter(|d| d.module_name == "bsimsoi");
    std::mem::swap(
        &mut releases.next().unwrap().folder_name,
        &mut releases.next().unwrap().folder_name,
    );
    assert!(std::panic::catch_unwind(|| catalog(swapped)).is_err());
}
