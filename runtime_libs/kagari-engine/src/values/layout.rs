//! Std types matched by name between a module and this engine (`docs/dev/src/std/builtins.md`,
//! "Compatibility"). A game keeps the std types it was compiled with; the engine reads and
//! builds their values in its own layout, [`STD_ADTS`](super::STD_ADTS).

use kagari_bytecode::{AdtType, Constant, Instr, Module, RandDomain, TypeId, Variant};
use kagari_vm::{Program, Value};

use super::table::{AdtDecl, StdTy, VariantDecl, legacy_default};
use super::{STD_ADTS, StdTypes};

/// Where a field the engine reads comes from.
enum Slot {
    /// This field of the game's value.
    Field(usize),
    /// The game's type has no such field: what the engine did before the field existed.
    Legacy(fn(&StdTypes) -> Value),
}

/// A variant of the game's type as one of the engine's.
struct Read {
    variant: u32,
    fields: Box<[Slot]>,
}

/// A variant of the engine's type as one of the game's: per field of the game's variant, the
/// engine field that fills it.
struct Write {
    variant: u32,
    fields: Box<[usize]>,
}

/// How the values of one std type convert, for a type whose layouts differ.
pub(super) struct Layout {
    /// By the game's variant; `None` for one the engine does not know, which the game never
    /// builds.
    read: Box<[Option<Read>]>,
    /// By the engine's variant; `None` for one the game's type lacks.
    write: Box<[Option<Write>]>,
}

impl Layout {
    /// The engine variant and fields of the game's value.
    pub fn read(
        &self,
        std: &StdTypes,
        variant: u32,
        fields: &[Value],
    ) -> Option<(u32, Vec<Value>)> {
        let read = self.read.get(usize::try_from(variant).ok()?)?.as_ref()?;
        let fields = read
            .fields
            .iter()
            .map(|slot| match slot {
                Slot::Field(index) => fields.get(*index).cloned(),
                Slot::Legacy(default) => Some(default(std)),
            })
            .collect::<Option<_>>()?;
        Some((read.variant, fields))
    }

    /// The game's variant and fields of an engine value.
    pub fn write(&self, variant: u32, fields: &[Value]) -> Option<(u32, Vec<Value>)> {
        let write = self.write.get(usize::try_from(variant).ok()?)?.as_ref()?;
        let fields = write
            .fields
            .iter()
            .map(|index| fields.get(*index).cloned())
            .collect::<Option<_>>()?;
        Some((write.variant, fields))
    }
}

/// The conversion of std type `t`, which the module declares as `ty`; `None` when both layouts
/// are the same. An error says what the game needs that this engine lacks.
pub(super) fn layout(program: &Program, t: StdTy, ty: TypeId) -> Result<Option<Layout>, String> {
    let decl = &STD_ADTS[t as usize];
    let Some(adt) = usize::try_from(ty.0)
        .ok()
        .and_then(|index| program.module().types.get(index))
    else {
        return Ok(None);
    };
    if adt.is_enum != decl.is_enum {
        return Err(format!("the type `{}` in another form", decl.path));
    }
    if same(program, decl, adt) {
        return Ok(None);
    }
    if matches!(t, StdTy::Option | StdTy::Result) {
        return Err(format!("another layout of `{}`", decl.path));
    }
    let mut read = Vec::with_capacity(adt.variants.len());
    let mut write: Vec<Option<Write>> = decl.variants.iter().map(|_| None).collect();
    for (index, file) in adt.variants.iter().enumerate() {
        let index = u32::try_from(index).unwrap_or(u32::MAX);
        match read_variant(program, t, decl, file) {
            Ok((variant, fields)) => {
                let engine = u32::try_from(variant).unwrap_or(u32::MAX);
                if let Some(slot) = write.get_mut(variant) {
                    *slot = Some(write_variant(index, file, &fields));
                }
                read.push(Some(Read {
                    variant: engine,
                    fields,
                }));
            }
            // A variant the game only names, in a type it uses, does no harm.
            Err(missing) if decl.is_enum && !builds(program.module(), ty, index) => {
                log::debug!("the game's std has {missing}, which it does not use");
                read.push(None);
            }
            Err(missing) => return Err(missing),
        }
    }
    Ok(Some(Layout {
        read: read.into(),
        write: write.into(),
    }))
}

/// Whether the module's type is exactly the engine's.
fn same(program: &Program, decl: &AdtDecl, adt: &AdtType) -> bool {
    adt.variants.len() == decl.variants.len()
        && adt.variants.iter().zip(decl.variants).all(|(file, own)| {
            program.string(file.name) == own.name
                && file.fields.len() == own.fields.len()
                && file
                    .fields
                    .iter()
                    .zip(own.fields)
                    .all(|(a, b)| a.map(|name| program.string(name)) == *b)
        })
}

/// The engine's index of the game's variant `file`, and where each of its fields comes from.
fn read_variant(
    program: &Program,
    t: StdTy,
    decl: &AdtDecl,
    file: &Variant,
) -> Result<(usize, Box<[Slot]>), String> {
    let name = program.string(file.name);
    let shown = if decl.is_enum {
        format!("{}::{name}", decl.path)
    } else {
        decl.path.to_owned()
    };
    let (variant, own): (usize, &VariantDecl) = decl
        .variants
        .iter()
        .enumerate()
        .find(|(_, own)| own.name == name)
        .ok_or_else(|| format!("`{shown}`"))?;
    // Named fields match by name, positional ones by position.
    let position = |index: usize, field: Option<&str>| match field {
        Some(field) => file
            .fields
            .iter()
            .position(|f| f.is_some_and(|f| program.string(f) == field)),
        None => file
            .fields
            .get(index)
            .filter(|f| f.is_none())
            .map(|_| index),
    };
    let mut fields = Vec::with_capacity(own.fields.len());
    let mut used = 0usize;
    for (index, field) in own.fields.iter().enumerate() {
        fields.push(match position(index, *field) {
            Some(index) => {
                used = used.saturating_add(1);
                Slot::Field(index)
            }
            None => match field.and_then(|field| legacy_default(t, field)) {
                Some(default) => Slot::Legacy(default),
                None => {
                    return Err(format!(
                        "`{shown}` without its field `{}`",
                        field.map_or_else(|| index.to_string(), str::to_owned)
                    ));
                }
            },
        });
    }
    if used != file.fields.len() {
        let unknown = file
            .fields
            .iter()
            .enumerate()
            .find(|(index, _)| {
                !fields
                    .iter()
                    .any(|slot| matches!(slot, Slot::Field(i) if i == index))
            })
            .map_or_else(String::new, |(index, name)| {
                name.map_or_else(|| index.to_string(), |name| program.string(name).to_owned())
            });
        return Err(format!("the field `{unknown}` of `{shown}`"));
    }
    Ok((variant, fields.into()))
}

/// Every field of the game's variant is read, so each has an engine field that fills it.
fn write_variant(variant: u32, file: &Variant, fields: &[Slot]) -> Write {
    let fields = (0..file.fields.len())
        .filter_map(|index| {
            fields
                .iter()
                .position(|slot| matches!(slot, Slot::Field(i) if *i == index))
        })
        .collect();
    Write { variant, fields }
}

/// Whether the module can make a value of `variant` of `ty` itself.
fn builds(module: &Module, ty: TypeId, variant: u32) -> bool {
    module
        .constants
        .iter()
        .any(|c| matches!(c, Constant::Adt { ty: t, variant: v, .. } if *t == ty && *v == variant))
        || module
            .functions
            .iter()
            .flat_map(|f| &f.code)
            .any(|instr| match instr {
                Instr::Adt {
                    ty: t, variant: v, ..
                } => *t == ty && *v == variant,
                Instr::Rand {
                    domain: RandDomain::Enum(t),
                    ..
                } => *t == ty,
                _ => false,
            })
}
