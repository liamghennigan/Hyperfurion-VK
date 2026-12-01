//! Compile whisper.cpp into this binary. Not a Cargo dependency.
//! Needs cmake, a C++ compiler, and curl on the machine that builds.
//! The finished binary does not need them.

#[path = "src/buildkit.rs"]
mod buildkit;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const WHISPER_URL: &str =
    "https://github.com/ggerganov/whisper.cpp/archive/refs/tags/v1.7.5.tar.gz";
const WHISPER_SHA256: &str = "2fda42b57b7b8427d724551bd041616d85401fb9382e42b0349132a28920a34f";
const MODEL_URL: &str =
    "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-tiny.en-q5_1.bin";
const MODEL_SHA256: &str = "c77c5766f1cef09b6b7d47f21b546cbddd4157886b3b5d6d4f709e91e66c7c2b";

fn main() {
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let src_tar = out.join("whisper.cpp-1.7.5.tar.gz");
    let src_dir = out.join("whisper.cpp-1.7.5");
    let build_dir = out.join("whisper-build");
    let model = out.join("ggml-tiny.en-q5_1.bin");
    let bridge_src = Path::new("native").join("bridge.cpp");
    let bridge_obj = out.join("bridge.o");

    println!("cargo:rerun-if-changed=native/bridge.cpp");
    println!("cargo:rerun-if-changed=native/linux_host.c");
    println!("cargo:rerun-if-changed=native/macos_host.c");
    println!("cargo:rerun-if-changed=native/macos_ws.c");
    println!("cargo:rerun-if-changed=native/windows_host.c");
    println!("cargo:rerun-if-changed=build.rs");

    fetch(&src_tar, WHISPER_URL, WHISPER_SHA256);
    fetch(&model, MODEL_URL, MODEL_SHA256);
    if buildkit::needs_unpack(src_dir.join("CMakeLists.txt").is_file()) {
        let status = Command::new("tar")
            .args(["-xzf", buildkit::path_text(src_tar.to_str()), "-C"])
            .arg(&out)
            .status()
            .expect("tar");
        if buildkit::command_failed(status.success()) {
            panic!("could not unpack whisper.cpp");
        }
    }
    if buildkit::needs_unpack(build_dir.join("CMakeCache.txt").is_file()) {
        configure(&src_dir, &build_dir);
    }
    let built = Command::new("cmake")
        .args(["--build", buildkit::path_text(build_dir.to_str()), "--parallel", "--config", "Release"])
        .status()
        .expect("cmake --build");
    if buildkit::command_failed(built.success()) {
        panic!("whisper.cpp failed to build");
    }

    let cxx = cxx_compiler(&build_dir);
    let include = src_dir.join("include");
    let ggml_include = src_dir.join("ggml").join("include");
    let compiled = Command::new(&cxx)
        .args(["-c", "-O2", "-std=c++17", "-DNDEBUG"])
        .arg("-I")
        .arg(&include)
        .arg("-I")
        .arg(&ggml_include)
        .arg(&bridge_src)
        .arg("-o")
        .arg(&bridge_obj)
        .status()
        .unwrap_or_else(|err| panic!("could not run {cxx}: {err}"));
    if buildkit::command_failed(compiled.success()) {
        panic!("speech bridge failed to compile");
    }

    let target = buildkit::env_or_empty(std::env::var("TARGET"));
    let host_name = match buildkit::host_source(&target) {
        Ok(name) => name,
        Err(err) => panic!("{err}"),
    };
    let host_obj = out.join(if target.contains("windows") { "host.obj" } else { "host.o" });
    let cc = c_compiler(&build_dir);
    compile_host(&cc, host_name, &host_obj, &target);

    let bridge_lib = out.join("libhfbridge.a");
    let host_lib = out.join("libhfhost.a");
    archive(&bridge_lib, &bridge_obj);
    if target.contains("apple") {
        let ws_obj = out.join("ws.o");
        compile_blocks(&cc, "native/macos_ws.c", &ws_obj);
        archive_many(&host_lib, &[&host_obj, &ws_obj]);
    } else {
        archive(&host_lib, &host_obj);
    }

    let speech_all = out.join("libspeechall.a");
    merge_speech(&speech_all, &bridge_lib, &build_dir);

    println!("cargo:rustc-env=HFVK_WHISPER_MODEL={}", model.display());
    println!("cargo:rustc-link-search=native={}", out.display());
    // One archive, wholly included, so whisper and ggml can call each other.
    println!("cargo:rustc-link-lib=static:+whole-archive=speechall");
    link_cxx_runtime(&cxx);
    println!("cargo:rustc-link-lib=static=hfhost");
    if target.contains("apple") {
        for framework in ["CoreFoundation", "CoreGraphics", "ApplicationServices", "AudioToolbox", "Network", "Accelerate"] {
            println!("cargo:rustc-link-arg=-framework");
            println!("cargo:rustc-link-arg={framework}");
        }
    }
}

fn archive(dest: &Path, object: &Path) {
    archive_many(dest, &[object]);
}

fn archive_many(dest: &Path, objects: &[&Path]) {
    let mut cmd = Command::new("ar");
    cmd.args(["rcs"]).arg(dest);
    for object in objects {
        cmd.arg(object);
    }
    let status = cmd.status().expect("ar");
    if buildkit::command_failed(status.success()) {
        panic!("ar failed for {}", dest.display());
    }
}

fn compile_blocks(cc: &str, src: &str, obj: &Path) {
    let status = Command::new(cc)
        .args(["-c", "-O2", "-fblocks", "-o"])
        .arg(obj)
        .arg(src)
        .status();
    match status {
        Ok(status) if status.success() => {}
        Ok(_) => panic!("failed to compile {src}"),
        Err(err) => panic!("could not run {cc} to compile {src}: {err}"),
    }
}

fn c_compiler(build: &Path) -> String {
    read_cache_compiler(build, "CMAKE_C_COMPILER").unwrap_or_else(|| "cc".to_string())
}

fn read_cache_compiler(build: &Path, key: &str) -> Option<String> {
    let text = fs::read_to_string(build.join("CMakeCache.txt")).ok()?;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix(&format!("{key}:FILEPATH=")) {
            if buildkit::non_empty(rest) {
                return Some(rest.to_string());
            }
        }
        if let Some(rest) = line.strip_prefix(&format!("{key}:STRING=")) {
            if buildkit::non_empty(rest) {
                return Some(rest.to_string());
            }
        }
    }
    None
}

fn compile_host(cc: &str, src: &str, obj: &Path, target: &str) {
    let status = if buildkit::is_msvc_cl(target, cc) {
        Command::new(cc)
            .args(["/nologo", "/c", "/O2", "/MT", "/Fo"])
            .arg(obj)
            .arg(src)
            .status()
    } else {
        Command::new(cc).args(["-c", "-O2", "-o"]).arg(obj).arg(src).status()
    };
    match status {
        Ok(status) if status.success() => {}
        Ok(_) => panic!("failed to compile {src}"),
        Err(err) => panic!("could not run {cc} to compile {src}: {err}"),
    }
}

fn configure(src: &Path, build: &Path) {
    let mut cmd = Command::new("cmake");
    cmd.arg("-S").arg(src).arg("-B").arg(build);
    cmd.args([
        "-DCMAKE_BUILD_TYPE=Release",
        "-DBUILD_SHARED_LIBS=OFF",
        "-DWHISPER_BUILD_TESTS=OFF",
        "-DWHISPER_BUILD_EXAMPLES=OFF",
        "-DGGML_NATIVE=OFF",
        "-DGGML_OPENMP=OFF",
        "-DGGML_METAL=OFF",
        "-DGGML_BLAS=OFF",
        "-DGGML_CUDA=OFF",
    ]);
    let target = buildkit::env_or_empty(std::env::var("TARGET"));
    if target.contains("linux") {
        cmd.arg("-DCMAKE_C_COMPILER=gcc");
        cmd.arg("-DCMAKE_CXX_COMPILER=g++");
    }
    if target.contains("windows") {
        cmd.arg("-DCMAKE_MSVC_RUNTIME_LIBRARY=MultiThreaded");
    }
    let status = cmd.status().expect("cmake");
        if buildkit::command_failed(status.success()) {
        panic!("cmake configure failed for whisper.cpp");
    }
}

fn merge_speech(dest: &Path, bridge: &Path, build: &Path) {
    let mut libs = Vec::new();
    collect_libs(build, &mut libs);
    if libs.is_empty() {
        panic!("whisper.cpp produced no static libraries in {}", build.display());
    }
    libs.sort_by_key(|path| {
        let name = buildkit::or_empty(path.file_name().and_then(|item| item.to_str()));
        buildkit::link_rank(name)
    });
    if buildkit::env_or_empty(std::env::var("TARGET")).contains("apple") {
        let mut cmd = Command::new("libtool");
        cmd.args(["-static", "-o"]).arg(dest).arg(bridge);
        for lib in &libs {
            cmd.arg(lib);
        }
        let status = cmd.status().expect("libtool");
        if buildkit::command_failed(status.success()) {
            panic!("could not combine speech libraries with libtool");
        }
        return;
    }
    let mut script = format!("create {}\naddlib {}\n", dest.display(), bridge.display());
    for lib in &libs {
        script.push_str(&format!("addlib {}\n", lib.display()));
    }
    script.push_str("save\nend\n");
    let mut child = Command::new("ar")
        .arg("-M")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("ar");
    use std::io::Write;
    child.stdin.as_mut().expect("stdin").write_all(script.as_bytes()).expect("write");
    let output = child.wait_with_output().expect("ar wait");
    if buildkit::command_failed(output.status.success()) {
        let err = String::from_utf8_lossy(&output.stderr);
        panic!("could not combine speech libraries: {err}");
    }
}

fn collect_libs(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_libs(&path, out);
            continue;
        }
        let name = buildkit::or_empty(path.file_name().and_then(|item| item.to_str()));
        if buildkit::is_speech_archive(name) {
            out.push(path);
        }
    }
}

fn cxx_compiler(build: &Path) -> String {
    read_cache_compiler(build, "CMAKE_CXX_COMPILER").unwrap_or_else(|| "c++".to_string())
}

fn link_cxx_runtime(cxx: &str) {
    let target = buildkit::env_or_empty(std::env::var("TARGET"));
    if target.contains("windows") {
        println!("cargo:rustc-link-lib=dylib=user32");
        println!("cargo:rustc-link-lib=dylib=winmm");
        return;
    }
    if target.contains("apple") {
        println!("cargo:rustc-link-lib=dylib=c++");
        return;
    }
    // Linux: pull libstdc++ and libgcc into the binary.
    if let Some(archive) = compiler_file(cxx, "libstdc++.a") {
        if let Some(dir) = archive.parent() {
            println!("cargo:rustc-link-search=native={}", dir.display());
        }
        println!("cargo:rustc-link-lib=static=stdc++");
    } else {
        println!("cargo:rustc-link-lib=dylib=stdc++");
    }
    if let Some(archive) = compiler_file(cxx, "libgcc.a") {
        if let Some(dir) = archive.parent() {
            println!("cargo:rustc-link-search=native={}", dir.display());
        }
        println!("cargo:rustc-link-lib=static=gcc");
    }
    println!("cargo:rustc-link-lib=dylib=pthread");
    println!("cargo:rustc-link-lib=dylib=dl");
    println!("cargo:rustc-link-lib=dylib=m");
}

fn compiler_file(cxx: &str, name: &str) -> Option<PathBuf> {
    for tool in [cxx, "g++", "c++"] {
        let Ok(output) = Command::new(tool).arg(format!("-print-file-name={name}")).output() else {
            continue;
        };
        if buildkit::command_failed(output.status.success()) {
            continue;
        }
        let text = buildkit::bytes_as_text(&output.stdout);
        let path = PathBuf::from(text.trim());
        if path.is_file() {
            return Some(path);
        }
    }
    None
}

fn fetch(dest: &Path, url: &str, sha256: &str) {
    if dest.is_file() {
        if let Some(got) = file_sha256(dest) {
            if buildkit::checksum_matches(&got, sha256) {
                return;
            }
        }
    }
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).expect("OUT_DIR");
    }
    if dest.exists() {
        let _ = fs::remove_file(dest);
    }
    let status = Command::new("curl")
        .args(["-fL", "--retry", "3", "--retry-delay", "2", "-o"])
        .arg(dest)
        .arg(url)
        .status()
        .unwrap_or_else(|err| panic!("curl is required to fetch {url}: {err}"));
        if buildkit::command_failed(status.success()) {
        panic!("failed to download {url}");
    }
    let got = match file_sha256(dest) {
        Some(got) => got,
        None => String::new(),
    };
    if buildkit::command_failed(buildkit::checksum_matches(&got, sha256)) {
        panic!("checksum mismatch for {url}: got {got}, expected {sha256}");
    }
}

fn file_sha256(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    Some(buildkit::sha256(&bytes))
}
