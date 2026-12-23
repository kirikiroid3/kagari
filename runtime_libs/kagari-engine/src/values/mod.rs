//! Std values: the std types resolved against the program, construction and the primitives
//! the typed decoders build on.

mod decode;
mod layout;
mod shader_args;
mod table;
#[cfg(test)]
mod tests;

use std::borrow::Cow;
use std::rc::Rc;

pub(crate) use decode::*;
pub(crate) use table::{STD_ADTS, StdTy};

use kagari_vm::{Adt, AdtTy, Program, RefRoot, Trap, TrapKind, TypeTable, Value, Vm};
use layout::Layout;

/// The `AdtTy` of every std type in [`STD_ADTS`], and how the values of those the program was
/// compiled with in another layout convert.
pub(crate) struct StdTypes {
    tys: [AdtTy; StdTy::COUNT],
    layouts: [Option<Box<Layout>>; StdTy::COUNT],
}

impl StdTypes {
    /// Resolves every std type: the module's type when the program interned it, else a
    /// synthetic one. An error says what the program needs that this engine lacks.
    pub fn resolve(types: &mut TypeTable, program: &Program) -> Result<StdTypes, String> {
        let tys = std::array::from_fn(|index| {
            let decl = &STD_ADTS[index];
            let names: Vec<&str> = decl.variants.iter().map(|v| v.name).collect();
            types.resolve(decl.path, &names, decl.is_enum)
        });
        let mut layouts = [const { None }; StdTy::COUNT];
        for ((slot, ty), t) in layouts.iter_mut().zip(&tys).zip(StdTy::ALL) {
            if let AdtTy::Module(ty) = ty {
                *slot = layout::layout(program, t, *ty)?.map(Box::new);
            }
        }
        Ok(StdTypes { tys, layouts })
    }

    /// Every std type as a synthetic one, for tests without a program.
    #[cfg(test)]
    pub fn synthetic() -> StdTypes {
        StdTypes {
            tys: std::array::from_fn(|index| AdtTy::Synthetic(index as u32)),
            layouts: [const { None }; StdTy::COUNT],
        }
    }

    pub fn ty(&self, t: StdTy) -> AdtTy {
        self.tys[t as usize]
    }

    /// A value of `t` in the program's layout, from the engine's `variant` and `fields`. A
    /// variant the program's type lacks is a bug of the import that returns it (it needs a new
    /// revision): compiled `match` code could take any arm for it, so the program gets a value
    /// it cannot read.
    pub fn make(&self, t: StdTy, variant: u32, fields: Vec<Value>) -> Value {
        let (variant, fields) = match &self.layouts[t as usize] {
            None => (variant, fields),
            Some(layout) => match layout.write(variant, &fields) {
                Some(value) => value,
                None => {
                    log::error!(
                        "the game does not know variant {variant} of `{}`",
                        STD_ADTS[t as usize].path
                    );
                    return Value::Uninit;
                }
            },
        };
        Value::Adt(Rc::new(Adt {
            ty: self.ty(t),
            variant,
            fields,
        }))
    }

    /// A variant without fields.
    pub fn unit(&self, t: StdTy, variant: u32) -> Value {
        self.make(t, variant, Vec::new())
    }

    /// `v` as a `t`, in the program's layout.
    fn adt<'v>(&self, v: &'v Value, t: StdTy) -> Result<&'v Adt, Trap> {
        match v {
            Value::Adt(adt) if adt.ty == self.ty(t) => Ok(adt),
            _ => Err(Trap::new(TrapKind::TagMismatch {
                expected: STD_ADTS[t as usize].path,
                found: tag_name(v),
            })),
        }
    }

    /// `(variant, fields)` in the engine's layout, after checking the value is a `t`; derefs
    /// nothing.
    pub fn variant<'v>(&self, v: &'v Value, t: StdTy) -> Result<(u32, Cow<'v, [Value]>), Trap> {
        let adt = self.adt(v, t)?;
        match &self.layouts[t as usize] {
            None => Ok((adt.variant, Cow::Borrowed(&adt.fields))),
            Some(layout) => layout
                .read(self, adt.variant, &adt.fields)
                .map(|(variant, fields)| (variant, Cow::Owned(fields)))
                .ok_or_else(|| {
                    host_trap(format!(
                        "malformed `{}`: variant {}",
                        STD_ADTS[t as usize].path, adt.variant
                    ))
                }),
        }
    }

    /// The fields of struct `t`, in the engine's layout.
    pub fn fields<'v>(&self, v: &'v Value, t: StdTy) -> Result<Cow<'v, [Value]>, Trap> {
        Ok(self.variant(v, t)?.1)
    }

    pub fn none(&self) -> Value {
        self.unit(StdTy::Option, 0)
    }

    pub fn some(&self, v: Value) -> Value {
        self.make(StdTy::Option, 1, vec![v])
    }

    pub fn ok(&self, v: Value) -> Value {
        self.make(StdTy::Result, 0, vec![v])
    }

    pub fn err(&self, v: Value) -> Value {
        self.make(StdTy::Result, 1, vec![v])
    }

    pub fn option<'v>(&self, v: &'v Value) -> Result<Option<&'v Value>, Trap> {
        // `std::Option` has one layout: `resolve` refuses any other.
        let adt = self.adt(v, StdTy::Option)?;
        match (adt.variant, adt.fields.as_slice()) {
            (1, [inner]) => Ok(Some(inner)),
            (0, []) => Ok(None),
            _ => Err(host_trap("malformed `std::Option`")),
        }
    }
}

/// A trap raised by an import.
pub(crate) fn host_trap(msg: impl Into<String>) -> Trap {
    Trap::new(TrapKind::Host(msg.into()))
}

/// The tag name traps report for `v`.
pub(crate) fn tag_name(v: &Value) -> &'static str {
    v.tag()
}

/// By-value argument `i`; a cell-rooted `Value::Ref` is loaded through `vm.load`.
pub(crate) fn arg(vm: &Vm, path: &str, args: &[Value], i: usize) -> Result<Value, Trap> {
    let Some(value) = args.get(i) else {
        return Err(host_trap(format!(
            "`{path}` expects {} arguments, found {}",
            i.saturating_add(1),
            args.len()
        )));
    };
    match value {
        Value::Ref(r) if matches!(r.root, RefRoot::Cell(_)) => vm.load(r),
        other => Ok(other.clone()),
    }
}
