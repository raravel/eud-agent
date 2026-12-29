use crate::onnxruntime::{host_tool, run};
use sha2::{Digest, Sha256};
use std::{fs, path::Path, process::Command};

fn verified(path: &Path, digest: &str) -> bool {
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let mut hash = Sha256::new();
    std::io::copy(&mut file, &mut hash).expect("read dictation resource");
    format!("{:x}", hash.finalize()) == digest
}

fn fetch(path: &Path, url: &str, digest: &str) {
    if verified(path, digest) {
        return;
    }
    let part = path.with_extension(format!("{}.part", std::process::id()));
    run(Command::new(host_tool("curl"))
        .args(["-fsSL", "--retry", "3", "-o"])
        .arg(&part)
        .arg(url));
    assert!(verified(&part, digest), "SHA-256 mismatch for {url}");
    fs::rename(part, path).expect("publish verified dictation resource");
}

pub fn stage(root: &Path) {
    println!("cargo:rerun-if-changed=dictation_bundle.rs");
    let out = root.join("resources/dictation");
    let cache = root.join("../target/whisper");
    fs::create_dir_all(&out).unwrap();
    fs::create_dir_all(&cache).unwrap();
    let vad = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("silero.onnx");
    fetch(
        &vad,
        "https://raw.githubusercontent.com/snakers4/silero-vad/be95df9152c0d7618fa1edfeb296fc3dae32376f/src/silero_vad/data/silero_vad.onnx",
        "1a153a22f4509e292a94e67d6f9b85e8deb25b4988682b7e174c65279d8788e3",
    );
    let zip = cache.join("whisper-1.8.2.zip");
    fetch(
        &zip,
        "https://github.com/ggml-org/whisper.cpp/releases/download/v1.8.2/whisper-bin-x64.zip",
        "b1514ebc099765e39fa37eb780b92a140a94c86bb0b3b3d98226b38825979732",
    );
    let files = [
        "whisper-cli.exe",
        "whisper.dll",
        "ggml.dll",
        "ggml-base.dll",
        "ggml-cpu.dll",
    ];
    run(Command::new(host_tool("tar"))
        .arg("-xmf")
        .arg(zip)
        .arg("-C")
        .arg(&cache)
        .args(files.map(|name| format!("Release/{name}"))));
    for name in files {
        let dest = out.join(name);
        println!("cargo:rerun-if-changed={}", dest.display());
        let data = fs::read(cache.join("Release").join(name)).unwrap();
        if fs::read(&dest).ok().as_ref() != Some(&data) {
            fs::write(dest, data).unwrap();
        }
    }
    stage_vulkan(root, &cache, &out.join("vulkan"));
}

fn stage_vulkan(root: &Path, cache: &Path, out: &Path) {
    const REV: &str = "96ec4d9823e9d0211944172da35f9f29134af990";
    println!("cargo:rerun-if-changed=dictation_vulkan.cpp");
    fs::create_dir_all(out).unwrap();
    let runtime = cache.join("vulkan.zip");
    fetch(&runtime,
        "https://api.nuget.org/v3-flatcontainer/whisper.net.runtime.vulkan/1.9.6/whisper.net.runtime.vulkan.1.9.6.nupkg",
        "d2fcb589269d1a70ae164f1402adba977aad3504579dfb50fe993674527be11e");
    let headers = cache.join("headers.zip");
    fetch(
        &headers,
        &format!("https://codeload.github.com/ggml-org/whisper.cpp/zip/{REV}"),
        "b11e0931fc90e3186c196f2fb3845a8018a8335db8e31fd03c559adb2bbce084",
    );
    let build = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("dictation");
    fs::create_dir_all(&build).unwrap();
    let source = format!("whisper.cpp-{REV}");
    run(Command::new(host_tool("tar"))
        .arg("-xmf")
        .arg(headers)
        .arg("-C")
        .arg(&build)
        .args([
            format!("{source}/include"),
            format!("{source}/ggml/include"),
        ]));
    run(Command::new(host_tool("tar"))
        .arg("-xmf")
        .arg(runtime)
        .arg("-C")
        .arg(&build)
        .arg("build/win-x64"));
    let compiler = cc::Build::new()
        .cpp(true)
        .cargo_metadata(false)
        .get_compiler();
    let exe = "dictation-vulkan.exe";
    run(compiler
        .to_command()
        .current_dir(&build)
        .args(["/nologo", "/EHsc", "/std:c++17", "/O2", "/MD"])
        .arg(format!("/I{source}/include"))
        .arg(format!("/I{source}/ggml/include"))
        .arg(root.join("dictation_vulkan.cpp"))
        .arg(format!("/Fe:{exe}")));
    for file in [
        "whisper.dll",
        "ggml-whisper.dll",
        "ggml-base-whisper.dll",
        "ggml-cpu-whisper.dll",
        "ggml-vulkan-whisper.dll",
        exe,
    ] {
        let dest = out.join(file);
        println!("cargo:rerun-if-changed={}", dest.display());
        let dir = if file == exe {
            build.clone()
        } else {
            build.join("build/win-x64")
        };
        let data = fs::read(dir.join(file)).unwrap();
        if fs::read(&dest).ok().as_ref() != Some(&data) {
            fs::write(dest, data).unwrap();
        }
    }
}
