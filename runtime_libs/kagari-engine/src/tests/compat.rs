//! Compatibility with games built by other Kagari versions (`docs/dev/src/std/builtins.md`,
//! "Compatibility"): the bytecode of released toolchains, and what the boot refuses.

use kagari_bytecode::{Constant, Feature, FnKind, Import, ImportId, Instr, Module, StrId, Variant};
use kagari_vm::{Program, Value, Vm};

use super::{TestPlatform, at_choice, key, line};
use crate::host::{Bindings, ImportSig};
use crate::story::StoryInput;
use crate::test_support::{STD_TYPES, compile};
use crate::values::{StdTy, StdTypes, decode_audio_fade};
use crate::{AudioCommand, Engine, Fade, FadeCurve, Key};

/// `game.kagari` of `tests/fixtures/releases/0.3.1`, built by the released 0.3.1 toolchain (0.4.0
/// builds the same bytes). The files are frozen: when a test here fails, the engine broke games
/// already built.
const STORY_0_3_1: &[u8] = include_bytes!("../../tests/fixtures/releases/0.3.1/story/main.kagari");
const STORY_0_3_1_SOURCE: &str = include_str!("../../tests/fixtures/releases/0.3.1/story/main.kix");
const STD_TYPES_0_3_1: &[u8] =
    include_bytes!("../../tests/fixtures/releases/0.3.1/std_types/main.kagari");

/// Plays the story fixture to its last line, choosing the second arm: the lines, the choice and
/// every audio command.
fn play(bytes: &[u8]) -> Vec<String> {
    let mut p = TestPlatform::default();
    let mut e = Engine::boot(bytes, &mut p, 0).unwrap();
    let mut log = Vec::new();
    let mut last = None;
    for now in (100..=20_000).step_by(100) {
        e.update(&mut p, now);
        assert_eq!(e.crash(), None);
        for command in e.take_audio() {
            match command {
                AudioCommand::Play {
                    id,
                    path,
                    gain,
                    fade_in: Fade { ms, curve },
                    delay_ms,
                    ..
                } => log.push(format!(
                    "{now} play {id} {path} gain {gain} in {ms} {curve:?} after {delay_ms}"
                )),
                AudioCommand::Stop {
                    id,
                    fade_out: Fade { ms, curve },
                } => log.push(format!("{now} stop {id} out {ms} {curve:?}")),
                AudioCommand::SetBusGain { .. } => {}
                other => log.push(format!("{now} {other:?}")),
            }
        }
        if at_choice(&e) {
            log.push(format!("{now} choice"));
            e.state.game.as_mut().unwrap().pending_input = Some(StoryInput::Select(1));
            last = None;
        } else {
            let shown = line(&e);
            if shown != last {
                log.push(format!("{now} line {}", shown.as_deref().unwrap_or("-")));
                last.clone_from(&shown);
            }
            if now % 2000 == 0 && shown.as_deref() != Some("End.") {
                key(&mut e, &mut p, Key::Space, now);
            }
        }
    }
    log
}

/// What the 0.3.1 engine does with the story, recorded from it. Its fades have no curve; the
/// desktop runtime played them linear in decibels, which is `Exponential`.
const STORY_LOG: [&str; 12] = [
    "100 play 1 a.ogg gain 1 in 300 Exponential after 0",
    "100 line One.",
    "2100 stop 1 out 1000 Exponential",
    "2100 play 2 b.ogg gain 1 in 1000 Exponential after 0",
    "2100 line Two.",
    "4100 choice",
    "4200 stop 2 out 400 Exponential",
    "4200 play 3 a.ogg gain 1 in 600 Exponential after 400",
    "4200 play 4 b.ogg gain 0.5 in 0 Exponential after 0",
    "4200 line Count 5",
    "6100 stop 3 out 0 Exponential",
    "6100 line End.",
];

#[test]
fn a_0_3_1_game_plays_as_it_did() {
    assert_eq!(play(STORY_0_3_1), STORY_LOG);
}

/// The same source built now differs only in the curve of its crossfades.
#[test]
fn a_rebuilt_game_gets_the_new_crossfade() {
    let expected: Vec<String> = STORY_LOG
        .iter()
        .map(|line| {
            let crossfade = ["in 300 ", "in 1000 ", "out 1000 "]
                .iter()
                .any(|fade| line.contains(fade));
            if crossfade {
                line.replace("Exponential", "ConstantPower")
            } else {
                (*line).to_owned()
            }
        })
        .collect();
    let rebuilt = play(&compile(STORY_0_3_1_SOURCE));
    assert_eq!(rebuilt, expected);
    assert_ne!(rebuilt, STORY_LOG);
}

/// `main` of the fixture builds a value of every std type and screens through the imports.
#[test]
fn a_0_3_1_game_with_every_std_type_boots() {
    assert_eq!(&STD_TYPES_0_3_1[12..16], b"V000");
    let mut p = TestPlatform::default();
    let mut e = Engine::boot(STD_TYPES_0_3_1, &mut p, 0).unwrap();
    e.update(&mut p, 100);
    assert_eq!(e.crash(), None);
}

#[test]
fn a_missing_field_reads_as_its_legacy_default() {
    let program = Program::load(STD_TYPES_0_3_1).unwrap();
    let mut vm = Vm::new(program.clone());
    let std = StdTypes::resolve(vm.types_mut(), &program).unwrap();
    let ms = |n| std.make(StdTy::Duration, 0, vec![Value::Int(n)]);
    let fade = std.make(
        StdTy::AudioFade,
        0,
        vec![
            ms(1),
            ms(2),
            Value::Bool(true),
            std.unit(StdTy::FadeCurve, FadeCurve::ConstantGain as u32),
        ],
    );
    // The game's own type has no `curve`, so the engine must not hand it one.
    let Value::Adt(raw) = &fade else { panic!() };
    assert_eq!(raw.fields.len(), 3);
    let fade = decode_audio_fade(&std, &fade).unwrap();
    assert_eq!((fade.fade_out_ms, fade.fade_in_ms), (1, 2));
    assert_eq!(fade.curve, FadeCurve::Exponential);
}

fn std_types() -> Module {
    kagari_bytecode::decode(&compile(STD_TYPES)).unwrap()
}

fn string(module: &mut Module, text: &str) -> StrId {
    let id = StrId(u32::try_from(module.strings.len()).unwrap());
    module.strings.push(text.to_owned());
    id
}

fn type_index(module: &Module, path: &str) -> usize {
    module
        .types
        .iter()
        .position(|ty| module.strings[ty.path.0 as usize] == path)
        .unwrap()
}

fn import_index(module: &Module, path: &str) -> usize {
    module
        .imports
        .iter()
        .position(|import| module.strings[import.path.0 as usize] == path)
        .unwrap()
}

/// The boot error of `module`, or `None` when it boots.
fn refusal(module: &Module) -> Option<String> {
    let bytes = kagari_bytecode::encode(module);
    Engine::boot(&bytes, &mut TestPlatform::default(), 0)
        .err()
        .map(|error| error.to_string())
}

fn needs(what: &str) -> Option<String> {
    Some(format!(
        "the game needs {what}, which this runtime does not provide"
    ))
}

#[test]
fn boot_refuses_an_import_it_lacks() {
    const EMPTY: &str = "std::screen::Screen::empty";
    let module = std_types();
    assert_eq!(refusal(&module), None);
    let index = import_index(&module, EMPTY);

    let mut other = module.clone();
    other.imports[index].rev = 7;
    assert_eq!(refusal(&other), needs(&format!("revision 7 of `{EMPTY}`")));

    let mut other = module.clone();
    let path = string(&mut other, "std::screen::Screen::newer");
    other.imports.push(Import {
        path,
        rev: 0,
        kind: FnKind::Const,
        params: 0,
        optional: false,
    });
    assert_eq!(refusal(&other), needs("`std::screen::Screen::newer`"));
    other.imports.last_mut().unwrap().optional = true;
    assert_eq!(refusal(&other), None);
}

/// Checked on the bindings: a module whose calls do not fit the import fails the verifier first.
#[test]
fn an_import_of_another_kind_or_arity_is_not_bound() {
    let bound = |change: &dyn Fn(&mut Import)| {
        let mut module = std_types();
        let path = string(&mut module, "std::system::nav::quit");
        let mut import = Import {
            path,
            rev: 0,
            kind: FnKind::Fn,
            params: 0,
            optional: false,
        };
        change(&mut import);
        module.imports.push(import);
        let program = Program::load(&kagari_bytecode::encode(&module)).unwrap();
        Bindings::new(&program).is_ok()
    };
    assert!(bound(&|_| {}));
    assert!(!bound(&|import| import.kind = FnKind::Const));
    assert!(!bound(&|import| import.params = 1));
}

/// `main` of the fixture, with HASIMP and a call of an import this engine lacks put in front.
#[test]
fn an_unbound_optional_import_is_reported_and_panics_when_called() {
    let mut module = std_types();
    let path = string(&mut module, "std::system::newer");
    let import = ImportId(u32::try_from(module.imports.len()).unwrap());
    module.imports.push(Import {
        path,
        rev: 2,
        kind: FnKind::Fn,
        params: 0,
        optional: true,
    });
    let main = module.functions.iter().position(|f| f.flags.main).unwrap();
    module.debug = None;
    module.functions[main].code = vec![
        Instr::HasImport { dst: 0, import },
        // Skips the call when the import is missing.
        Instr::JmpNot {
            cond: 0,
            target: kagari_bytecode::Label(3),
        },
        Instr::CallImp {
            dst: 0,
            args: 0,
            argc: 0,
            import,
        },
        Instr::Unreachable,
    ];
    let error = refusal(&module).unwrap();
    assert!(error.contains("unreachable"), "{error}");
    module.functions[main].code.remove(1);
    let error = refusal(&module).unwrap();
    assert!(
        error.contains("this runtime does not provide `std::system::newer`"),
        "{error}"
    );
}

#[test]
fn boot_refuses_a_std_type_it_cannot_read() {
    const FADE: &str = "std::screen::audio::AudioFade";
    let module = std_types();
    let index = type_index(&module, FADE);

    // A field this engine does not know.
    let mut other = module.clone();
    let name = string(&mut other, "pan");
    other.types[index].variants[0].fields[3] = Some(name);
    assert_eq!(
        refusal(&other),
        needs(&format!("the field `pan` of `{FADE}`"))
    );

    // A field this engine always reads.
    let mut other = module.clone();
    let name = string(&mut other, "length");
    let duration = type_index(&module, "std::time::Duration");
    other.types[duration].variants[0].fields[0] = Some(name);
    assert_eq!(
        refusal(&other),
        needs("`std::time::Duration` without its field `ms`")
    );
}

#[test]
fn boot_refuses_an_unknown_variant_only_when_the_game_builds_it() {
    const RESIZE: &str = "std::screen::Resize";
    let mut module = std_types();
    let index = type_index(&module, RESIZE);
    let name = string(&mut module, "Tile");
    let variant = u32::try_from(module.types[index].variants.len()).unwrap();
    module.types[index].variants.push(Variant {
        name,
        fields: Vec::new(),
    });
    assert_eq!(refusal(&module), None);
    module.constants.push(Constant::Adt {
        ty: kagari_bytecode::TypeId(u32::try_from(index).unwrap()),
        variant,
        fields: Vec::new(),
    });
    assert_eq!(refusal(&module), needs(&format!("`{RESIZE}::Tile`")));
}

#[test]
fn boot_refuses_a_required_feature_it_lacks() {
    let mut module = std_types();
    let name = string(&mut module, "text.linebreak.9");
    module.features.push(Feature {
        name,
        required: false,
    });
    assert_eq!(refusal(&module), None);
    module.features[0].required = true;
    assert_eq!(
        refusal(&module),
        needs("the engine feature `text.linebreak.9`")
    );
}

#[test]
fn a_boot_error_names_the_version_that_built_the_game() {
    let note = format!(
        " (built with Kagari 99.0.0; this runtime is {})",
        env!("CARGO_PKG_VERSION")
    );
    let mut module = std_types();
    module.producer = Some("99.0.0".to_owned());
    assert_eq!(refusal(&module), None);
    let index = import_index(&module, "std::screen::Screen::empty");
    module.imports[index].rev = 1;
    let error = refusal(&module).unwrap();
    assert!(error.ends_with(&note), "{error}");

    // Also when the file does not decode: an opcode of the future.
    module.imports[index].rev = 0;
    let main = module.functions.iter().position(|f| f.flags.main).unwrap();
    module.functions[main]
        .code
        .insert(0, Instr::Clear { reg: 0xABCD });
    module.debug = None;
    let mut bytes = kagari_bytecode::encode(&module);
    let clear = [6u8, 0, 0xCD, 0xAB, 0, 0, 0, 0];
    let at = bytes.windows(8).position(|w| w == clear).unwrap();
    bytes[at] = 0xFE;
    let error = Engine::boot(&bytes, &mut TestPlatform::default(), 0)
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains("unknown opcode 0x00FE"), "{error}");
    assert!(error.ends_with(&note), "{error}");
}

/// Reordered variants and fields convert both ways.
#[test]
fn std_values_convert_by_name() {
    let mut module = std_types();
    let point = type_index(&module, "std::screen::Point");
    module.types[point].variants[0].fields.reverse();
    let flip = type_index(&module, "std::screen::Flip");
    module.types[flip].variants.reverse();
    let program = Program::load(&kagari_bytecode::encode(&module)).unwrap();
    let mut vm = Vm::new(program.clone());
    let std = StdTypes::resolve(vm.types_mut(), &program).unwrap();

    let value = std.make(StdTy::Point, 0, vec![Value::Int(1), Value::Int(2)]);
    let Value::Adt(raw) = &value else { panic!() };
    assert!(matches!(raw.fields[..], [Value::Int(2), Value::Int(1)]));
    let fields = std.fields(&value, StdTy::Point).unwrap();
    assert!(matches!(fields[..], [Value::Int(1), Value::Int(2)]));

    let value = std.unit(StdTy::Flip, 0);
    let Value::Adt(raw) = &value else { panic!() };
    assert_eq!(raw.variant, 3);
    assert_eq!(std.variant(&value, StdTy::Flip).unwrap().0, 0);
}

/// Every import row is what std declares, and every builtin the compiler does not lower to
/// instructions has a row.
#[test]
fn import_tables_match_std() {
    const INTRINSICS: [&str; 20] = [
        "std::Decimal::from_int",
        "std::Integer::into",
        "std::Integer::saturate",
        "std::Rat::new",
        "std::Rat::to_decimal",
        "std::Vec::get",
        "std::Vec::is_empty",
        "std::Vec::len",
        "std::Vec::new",
        "std::Vec::push",
        "std::Vec::set",
        "std::narrative::push_step",
        "std::narrative::rng_choose",
        "std::narrative::text::concat",
        "std::narrative::text::effect",
        "std::narrative::text::mono_ruby",
        "std::narrative::text::ruby",
        "std::narrative::text::to_text",
        "std::screen::shader::erase_args",
        "std::screen::shader::erase_shader",
    ];
    // `asset` and `system_font` take a constant path, which is a constant of the module.
    const CONSTANT_ONLY: [&str; 2] = ["std::asset", "std::system_font"];
    let abi = include_str!(
        "../../../../core/kagari-lang/src/emit/snapshots/kagari_lang__emit__tests__std_abi.snap"
    );
    let declared: Vec<&str> = abi
        .lines()
        .filter_map(|line| line.strip_prefix("fn "))
        .collect();
    let rows: Vec<String> = Bindings::rows()
        .map(|sig: &ImportSig| {
            format!(
                "{}@{} {}({})",
                sig.path,
                sig.rev,
                sig.kind.name(),
                sig.params
            )
        })
        .collect();
    let path = |declared: &str| declared.split('@').next().unwrap().to_owned();
    for declared in &declared {
        let path = path(declared);
        assert!(
            rows.iter().any(|row| row == declared)
                || INTRINSICS.contains(&path.as_str())
                || CONSTANT_ONLY.contains(&path.as_str()),
            "no import row for `{declared}`"
        );
    }
    // A row that is not the current declaration is an old revision of one.
    for row in &rows {
        assert!(
            declared
                .iter()
                .any(|d| d == row || (path(d) == path(row) && *d > row.as_str())),
            "`{row}` is not a std builtin"
        );
    }
}
