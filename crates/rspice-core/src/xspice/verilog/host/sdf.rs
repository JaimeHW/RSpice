//! SDF back-annotation for the event host. All checks and bindings complete
//! before a new timing table can be installed.
mod bind;
mod numbers;
mod reader;
mod syntax;

#[cfg(test)]
mod tests;

use super::super::effects::{self, HdlEffects, HdlSeverity, HdlStream, files::FileOp};
use super::{CanonicalDigitalPlan, DigitalHost, DigitalScalar, checks::TimingChecks, delays};
use crate::config::HdlDelaySelect;
pub(super) use bind::Changes;
use numbers::Selection;
use rspice_veriloga::canonical_ir::DigitalClock;
use rspice_veriloga::canonical_ir::digital::{
    DigitalScopeId, DigitalScopeKind, DigitalSystemArgument as Arg, DigitalSystemCall,
    DigitalSystemCallId, DigitalSystemCallKind,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Request {
    site: DigitalSystemCallId,
    file: String,
    config: String,
    controls: [String; 3],
    digest: [u8; 32],
}

#[derive(Clone, Debug, Default)]
pub(super) struct State {
    changes: Changes,
    pub(super) requests: Vec<Request>,
}

pub(super) struct Runtime<'a> {
    pub(super) state: &'a mut Option<Arc<State>>,
    pub(super) pending: &'a mut Option<delays::PendingDrives>,
    pub(super) checks: &'a mut Option<TimingChecks>,
    pub(super) drops: delays::Drops,
}

fn argument(
    site: &DigitalSystemCall,
    args: &[DigitalScalar],
    index: usize,
) -> Result<String, String> {
    match site.arguments.get(index) {
        None | Some(Arg::Empty) => return Ok(String::new()),
        Some(Arg::Value { operand, .. }) => {
            if let Some(DigitalScalar::FourState(bits)) = args.get(*operand as usize)
                && bits.has_unknown()
            {
                return Err(format!("SDF argument {} contains X or Z", index + 1));
            }
        }
        _ => {}
    }
    effects::string_argument(site, args, index)
        .ok_or_else(|| format!("SDF argument {} must be a string", index + 1))
}

fn scope(plan: &CanonicalDigitalPlan, site: &DigitalSystemCall) -> Result<DigitalScopeId, String> {
    match site.arguments.get(1) {
        Some(Arg::Scope(id)) => return Ok(*id),
        None | Some(Arg::Empty) => {}
        _ => return Err("SDF scope must name a module instance".into()),
    }
    let mut id = Some(site.scope);
    while let Some(scope) = id.and_then(|id| plan.scopes.get(id.index())) {
        if scope.kind == DigitalScopeKind::Module {
            return Ok(scope.id);
        }
        id = scope.parent;
    }
    Err("no enclosing SDF module instance".into())
}

fn input(effects: &HdlEffects, name: &str) -> Result<String, String> {
    let options = effects.file_options();
    let path = options.resolve_read(name)?;
    let bytes = effects
        .files
        .view(options, &path, name)?
        .ok_or_else(|| format!("SDF input file '{name}' not found"))?;
    String::from_utf8(bytes).map_err(|_| format!("SDF input file '{name}' is not UTF-8"))
}

fn configure<'a>(config: &'a str, overrides: &'a [String; 3]) -> Result<[&'a str; 3], String> {
    let mut controls = [""; 3];
    for (line, text) in config.lines().enumerate() {
        let text = text.split("//").next().unwrap_or_default();
        for directive in text.split(';').map(str::trim).filter(|s| !s.is_empty()) {
            let error = || {
                format!(
                    "line {}: unsupported SDF configuration '{directive}'",
                    line + 1
                )
            };
            let (key, value) = directive.split_once('=').ok_or_else(error)?;
            let index = match key.trim().to_ascii_uppercase().as_str() {
                "MTM_SPEC" => 0,
                "SCALE_FACTORS" => 1,
                "SCALE_TYPE" => 2,
                _ => return Err(error()),
            };
            let value = value.trim();
            if value.is_empty() {
                return Err(error());
            }
            controls[index] = value;
        }
    }
    for (dest, value) in controls.iter_mut().zip(overrides) {
        if !value.is_empty() {
            *dest = value;
        }
    }
    Ok(controls)
}

impl Runtime<'_> {
    fn prepare(
        &self,
        plan: &CanonicalDigitalPlan,
        effects: &HdlEffects,
        request: &Request,
    ) -> Result<(Changes, String, [u8; 32]), String> {
        let site = plan
            .system_calls
            .get(request.site.index())
            .filter(|site| site.kind == DigitalSystemCallKind::SdfAnnotate)
            .ok_or("unknown SDF call site")?;
        let root = scope(plan, site)?;
        let source = input(effects, &request.file)?;
        let config = if request.config.is_empty() {
            String::new()
        } else {
            input(effects, &request.config)?
        };
        let [mtm, factors, from] = configure(&config, &request.controls)
            .map_err(|e| format!("{}: {e}", request.config))?;
        let default = match effects.config.delay_select {
            HdlDelaySelect::Min => 0,
            HdlDelaySelect::Typ => 1,
            HdlDelaySelect::Max => 2,
        };
        let selection =
            Selection::new(plan.timing.precision_exponent, default, mtm, factors, from)?;
        let empty = Changes::default();
        let prior = self.state.as_ref().map_or(&empty, |state| &state.changes);
        let (changes, report) = prior
            .bind(plan, root, &source, selection)
            .map_err(|e| format!("{}: {e}", request.file))?;
        let mut hash = blake3::Hasher::new();
        hash.update(&root.0.to_le_bytes()).update(&[default as u8]);
        for text in [&source[..], &config, mtm, factors, from] {
            hash.update(&(text.len() as u64).to_le_bytes())
                .update(text.as_bytes());
        }
        Ok((changes, report, *hash.finalize().as_bytes()))
    }

    /// Pending drives already have absolute delivery ticks. Only future
    /// changes consult the new path tables or timing-check windows.
    fn install(&mut self, plan: &CanonicalDigitalPlan, request: Request, changes: Changes) {
        if !changes.paths.is_empty()
            && let Some(paths) = self.pending.as_mut().and_then(|p| p.paths.as_mut())
        {
            paths.annotate(plan, self.drops, &changes);
        }
        if !changes.checks.is_empty()
            && let Some(checks) = self.checks.as_mut()
        {
            checks.annotate(&changes);
        }
        let state = Arc::make_mut(self.state.get_or_insert_with(Arc::default));
        state.changes = changes;
        state.requests.push(request);
    }

    pub(super) fn annotate(
        &mut self,
        plan: &CanonicalDigitalPlan,
        effects: &mut HdlEffects,
        site: &DigitalSystemCall,
        args: &[DigitalScalar],
        clock: Option<DigitalClock>,
    ) -> Result<(), String> {
        let mut request = Request {
            site: site.id,
            file: argument(site, args, 0)?,
            config: argument(site, args, 2)?,
            controls: [
                argument(site, args, 4)?,
                argument(site, args, 5)?,
                argument(site, args, 6)?,
            ],
            digest: [0; 32],
        };
        if request.file.is_empty() {
            return Err("missing SDF file name".into());
        }
        let log = argument(site, args, 3)?;
        let (changes, report, digest) = self.prepare(plan, effects, &request)?;
        request.digest = digest;
        let text = format!("{}:\n{report}", request.file);
        if log.is_empty() {
            effects.record(
                plan,
                site,
                clock,
                HdlStream::Diagnostic {
                    severity: HdlSeverity::Info,
                },
                text,
            );
        } else {
            let options = effects.file_options();
            let path = options.resolve_write(&log)?;
            if !options.store.can_create(&path)
                || path == options.resolve_read(&request.file)?
                || (!request.config.is_empty() && path == options.resolve_read(&request.config)?)
            {
                return Err(format!("cannot create SDF log '{log}'"));
            }
            effects.files.journal(FileOp::Create {
                path: path.clone(),
                truncate: true,
            });
            effects.files.journal(FileOp::Append {
                path: path.clone(),
                bytes: text.as_bytes().to_vec(),
            });
            effects.files.journal(FileOp::Close { path });
            effects.record(
                plan,
                site,
                clock,
                HdlStream::File {
                    handle: 0,
                    path: log,
                },
                text,
            );
        }
        self.install(plan, request, changes);
        Ok(())
    }
}

impl DigitalHost {
    /// Replay on the private restore candidate. The annotation log belongs to
    /// the original call, so recovery never emits it a second time.
    pub(super) fn restore_annotations(&mut self, requests: &[Request]) -> Result<(), String> {
        let mut runtime = Runtime {
            state: &mut self.annotations,
            pending: &mut self.pending,
            checks: &mut self.checks,
            drops: self.drops,
        };
        for request in requests {
            let (changes, _, digest) = runtime.prepare(&self.plan, &self.effects, request)?;
            if digest != request.digest {
                return Err(format!(
                    "SDF checkpoint identity differs for '{}'",
                    request.file
                ));
            }
            runtime.install(&self.plan, request.clone(), changes);
        }
        Ok(())
    }
}
