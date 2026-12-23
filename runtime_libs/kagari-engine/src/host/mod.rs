//! Host dispatch: every `ImportId` bound once to a std import, and the `Host` the VM calls.

use kagari_vm::{FnKind, Host, HostFn, ImportId, Program, Trap, Value, Vm};

use crate::HostCtx;
use crate::audio::AudioImport;
use crate::saves::SavesImport;
use crate::screen::ScreenImport;
use crate::story::narrative::NarrativeImport;
use crate::system::imports::SystemImport;
use crate::system::nav::NavImport;
use crate::ui::{self, UiImport};

/// The behaviours that belong to no single import and changed since 0.4.0, by the feature name
/// a game built for the new behaviour requires. A game that does not name one gets the old
/// behaviour.
const FEATURES: &[&str] = &[];

/// What an `import_table!` row provides.
pub(crate) struct ImportSig {
    pub path: &'static str,
    /// `(path, rev)` is one behaviour, for good.
    pub rev: u16,
    pub kind: FnKind,
    /// The parameter count, `self` included.
    pub params: u16,
}

/// A std import, by module.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum StdImport {
    Screen(ScreenImport),
    Audio(AudioImport),
    Narrative(NarrativeImport),
    System(SystemImport),
    Nav(NavImport),
    Saves(SavesImport),
    Ui(UiImport),
}

impl StdImport {
    /// Revision `rev` of the import whose std path is `path`; the first module that accepts it
    /// wins.
    fn find(path: &str, rev: u16) -> Option<StdImport> {
        ScreenImport::find(path, rev)
            .map(StdImport::Screen)
            .or_else(|| AudioImport::find(path, rev).map(StdImport::Audio))
            .or_else(|| NarrativeImport::find(path, rev).map(StdImport::Narrative))
            .or_else(|| SystemImport::find(path, rev).map(StdImport::System))
            .or_else(|| NavImport::find(path, rev).map(StdImport::Nav))
            .or_else(|| SavesImport::find(path, rev).map(StdImport::Saves))
            .or_else(|| UiImport::find(path, rev).map(StdImport::Ui))
    }

    fn sig(self) -> &'static ImportSig {
        match self {
            StdImport::Screen(import) => import.sig(),
            StdImport::Audio(import) => import.sig(),
            StdImport::Narrative(import) => import.sig(),
            StdImport::System(import) => import.sig(),
            StdImport::Nav(import) => import.sig(),
            StdImport::Saves(import) => import.sig(),
            StdImport::Ui(import) => import.sig(),
        }
    }

    fn call(self, ctx: &mut HostCtx, vm: &mut Vm, args: Vec<Value>) -> Result<Value, Trap> {
        match self {
            StdImport::Screen(import) => import.call(ctx, vm, args),
            StdImport::Audio(import) => import.call(ctx, vm, args),
            StdImport::Narrative(import) => import.call(ctx, vm, args),
            StdImport::System(import) => import.call(ctx, vm, args),
            StdImport::Nav(import) => import.call(ctx, vm, args),
            StdImport::Saves(import) => import.call(ctx, vm, args),
            StdImport::Ui(import) => import.call(ctx, vm, args),
        }
    }
}

/// The std import of every `ImportId`, indexed by `ImportId.0`; `None` for an optional import
/// this engine lacks.
#[derive(Default)]
pub(crate) struct Bindings {
    imports: Vec<Option<StdImport>>,
}

impl Bindings {
    /// Checks the features `program` requires and binds its imports. An error says what the
    /// program needs that this engine lacks.
    pub fn new(program: &Program) -> Result<Bindings, String> {
        let module = program.module();
        if let Some(name) = module
            .features
            .iter()
            .filter(|f| f.required)
            .map(|f| program.string(f.name))
            .find(|name| !FEATURES.contains(name))
        {
            return Err(format!("the engine feature `{name}`"));
        }
        let imports = module
            .imports
            .iter()
            .map(|import| {
                let path = program.string(import.path);
                let bound = StdImport::find(path, import.rev).filter(|bound| {
                    let sig = bound.sig();
                    sig.kind == import.kind && sig.params == import.params
                });
                match bound {
                    None if !import.optional => Err(if import.rev == 0 {
                        format!("`{path}`")
                    } else {
                        format!("revision {} of `{path}`", import.rev)
                    }),
                    bound => Ok(bound),
                }
            })
            .collect::<Result<_, _>>()?;
        Ok(Bindings { imports })
    }

    /// Every row of the import tables.
    #[cfg(test)]
    pub fn rows() -> impl Iterator<Item = &'static ImportSig> {
        fn sigs<T>(rows: &'static [(T, ImportSig)]) -> impl Iterator<Item = &'static ImportSig> {
            rows.iter().map(|(_, sig)| sig)
        }
        sigs(ScreenImport::ALL)
            .chain(sigs(AudioImport::ALL))
            .chain(sigs(NarrativeImport::ALL))
            .chain(sigs(SystemImport::ALL))
            .chain(sigs(NavImport::ALL))
            .chain(sigs(SavesImport::ALL))
            .chain(sigs(UiImport::ALL))
    }

    pub fn get(&self, id: ImportId) -> Option<StdImport> {
        *self.imports.get(usize::try_from(id.0).ok()?)?
    }
}

impl Host for HostCtx<'_> {
    fn import(&mut self, vm: &mut Vm, import: ImportId, args: Vec<Value>) -> Result<Value, Trap> {
        let Some(bound) = self.state.system.imports.get(import) else {
            let program = vm.program();
            let path = usize::try_from(import.0)
                .ok()
                .and_then(|index| program.module().imports.get(index))
                .map_or("?", |import| program.string(import.path));
            return Err(Trap::host(format!(
                "this runtime does not provide `{path}`"
            )));
        };
        bound.call(self, vm, args)
    }

    fn has_import(&self, import: ImportId) -> bool {
        self.state.system.imports.get(import).is_some()
    }

    fn call_host_fn(&mut self, vm: &mut Vm, f: &HostFn, args: Vec<Value>) -> Result<Value, Trap> {
        ui::call_host_fn(self, vm, f, args)
    }
}
