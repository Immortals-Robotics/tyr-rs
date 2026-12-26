//! Regenerates the league protobuf code and fails when it differs from the committed files.
//! `BLESS=1 cargo test -p proto --test drift` rewrites them. Without `--test drift`, a unit test that
//! fails on the changed files stops cargo before it gets here. The library has to compile first: if
//! `src/gen` is broken, for example by a merge conflict, restore it from git and then bless.

#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::{env, fs};

use prost_types::{DescriptorProto, EnumDescriptorProto, FileDescriptorProto, FileDescriptorSet};

/// Import directories, and the files compiled with them. The simulation files import the vision
/// and common files by bare name; they get the game controller's copies, which are newer.
const FAMILIES: [(&[&str], &[&str]); 3] = [
    (
        &["ssl-game-controller"],
        &[
            "rcon/ssl_gc_rcon_remotecontrol.proto",
            "state/ssl_gc_referee_message.proto",
            "tracker/ssl_vision_wrapper_tracked.proto",
            "vision/ssl_vision_wrapper.proto",
        ],
    ),
    (
        &["ssl-simulation-protocol", "ssl-game-controller/vision", "ssl-game-controller/state"],
        &[
            "ssl_simulation_control.proto",
            "ssl_simulation_synchronous.proto",
            "erforce/ssl_simulation_custom_erforce_realism.proto",
            "erforce/ssl_simulation_custom_erforce_robot_spec.proto",
        ],
    ),
    (&["grsim"], &["grSim_Packet.proto", "grSim_Robotstatus.proto"]),
];

/// The module a file's messages go to. The league files declare no package and reuse names, so
/// the module takes the package's place.
fn module(file: &str) -> Option<&'static str> {
    Some(match file.rsplit('/').next()? {
        "ssl_gc_common.proto" | "ssl_gc_geometry.proto" => "common",
        "ssl_gc_game_event.proto" | "ssl_gc_referee_message.proto" => "referee",
        "ssl_gc_rcon.proto" | "ssl_gc_rcon_remotecontrol.proto" => "rcon",
        "ssl_vision_detection_tracked.proto" | "ssl_vision_wrapper_tracked.proto" => "tracker",
        name if name.starts_with("ssl_vision_") => "vision",
        name if name.starts_with("ssl_simulation_") => "sim",
        name if name.starts_with("grSim_") => "grsim",
        _ => return None,
    })
}

/// `SSL_DetectionFrame` in module `vision` is `vision::DetectionFrame`. Names are not on the wire.
fn strip(name: &mut Option<String>) {
    if let Some(rest) = name.as_ref().and_then(|n| n.strip_prefix("SSL_")) {
        *name = Some(rest.to_owned());
    }
}

fn strip_enum(e: &mut EnumDescriptorProto) {
    strip(&mut e.name);
    e.value.iter_mut().for_each(|v| strip(&mut v.name));
}

fn qualify(message: &mut DescriptorProto, types: &[(String, String)]) {
    for field in &mut message.field {
        let Some(name) = &mut field.type_name else { continue };
        // `.Referee.Stage` is qualified by its first part. `.google.protobuf.Any` has no entry.
        let (top, nested) = name[1..].split_once('.').unwrap_or((&name[1..], ""));
        if let Some((_, new)) = types.iter().find(|(old, _)| old == top) {
            *name = if nested.is_empty() { new.clone() } else { format!("{new}.{nested}") };
        }
    }
    message.nested_type.iter_mut().for_each(|m| qualify(m, types));
}

/// Compiles every family and moves each file into its module.
fn descriptors(root: &Path) -> FileDescriptorSet {
    let mut set = FileDescriptorSet::default();
    for (includes, files) in FAMILIES {
        let includes = includes.iter().map(|dir| root.join("proto").join(dir));
        let compiled = protox::compile(files, includes).unwrap_or_else(|e| panic!("{e:?}"));
        let mut types = Vec::new();
        let mut kept = Vec::new();
        for mut file in compiled.file {
            let Some(module) = module(file.name()) else {
                // `any.proto`: prost-build needs the definition, and refers to `prost_types`.
                kept.push(file);
                continue;
            };
            let mut rename = |name: &mut Option<String>| {
                let old = name.clone().unwrap();
                strip(name);
                types.push((old, format!(".{module}.{}", name.as_ref().unwrap())));
            };
            file.message_type.iter_mut().for_each(|m| rename(&mut m.name));
            file.enum_type.iter_mut().for_each(|e| rename(&mut e.name));
            file.enum_type.iter_mut().for_each(strip_enum);
            file.package = Some(module.to_owned());
            kept.push(file);
        }
        for file in &mut kept {
            file.message_type.iter_mut().for_each(|m| qualify(m, &types));
        }
        // The simulation family compiles the vision and common files a second time.
        let base = |f: &FileDescriptorProto| f.name().rsplit('/').next().unwrap().to_owned();
        kept.retain(|f| set.file.iter().all(|seen| base(seen) != base(f)));
        set.file.extend(kept);
    }
    set
}

fn entries(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<_> = fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).collect();
    files.sort();
    files
}

fn proto_files(dir: &Path, names: &mut Vec<String>) {
    for path in entries(dir) {
        if path.is_dir() {
            proto_files(&path, names);
        } else if path.extension().is_some_and(|e| e == "proto") {
            names.push(path.file_name().unwrap().to_str().unwrap().to_owned());
        }
    }
}

#[test]
fn every_proto_file_is_compiled() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut present = Vec::new();
    proto_files(&root.join("proto"), &mut present);
    let set = descriptors(root);
    let mut compiled: Vec<_> = set
        .file
        .iter()
        .map(|f| f.name().rsplit('/').next().unwrap())
        .filter(|&name| name != "any.proto")
        .collect();
    present.sort();
    compiled.sort();
    assert_eq!(present, compiled, "add the new file to FAMILIES and module()");
}

#[test]
fn generated_code_is_current() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let fresh = Path::new(env!("CARGO_TARGET_TMPDIR")).join("proto-gen");
    let committed = root.join("src/gen");
    let _ = fs::remove_dir_all(&fresh);
    fs::create_dir_all(&fresh).unwrap();
    prost_build::Config::new().out_dir(&fresh).compile_fds(descriptors(root)).unwrap();

    let bless = env::var_os("BLESS").is_some();
    if bless {
        let _ = fs::remove_dir_all(&committed);
        fs::create_dir_all(&committed).unwrap();
        for file in entries(&fresh) {
            fs::copy(&file, committed.join(file.file_name().unwrap())).unwrap();
        }
    }

    let names =
        |files: &[PathBuf]| -> Vec<_> { files.iter().map(|f| f.file_name().unwrap().to_owned()).collect() };
    let (fresh, committed) = (entries(&fresh), entries(&committed));
    assert_eq!(names(&fresh), names(&committed), "run BLESS=1 cargo test -p proto --test drift");
    for (new, old) in fresh.iter().zip(&committed) {
        let same = fs::read(new).unwrap() == fs::read(old).unwrap();
        assert!(same, "{} is out of date: run BLESS=1 cargo test -p proto --test drift", old.display());
    }
}
