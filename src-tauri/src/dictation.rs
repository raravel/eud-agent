use std::{path::Path, process::Stdio, time::Duration};
use tauri::{
    ipc::{InvokeBody, Request},
    Manager,
};
use tokio::{io::AsyncWriteExt, process::Command, sync::Semaphore};

static INFERENCE: Semaphore = Semaphore::const_new(1);

#[tauri::command]
pub async fn transcribe_dictation(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::ipc::AppManaged>,
    request: Request<'_>,
) -> Result<String, String> {
    let InvokeBody::Raw(pcm) = request.body() else {
        return Err("invalid audio".into());
    };
    let language = match request
        .headers()
        .get("x-language")
        .and_then(|v| v.to_str().ok())
    {
        Some("ko") => "ko",
        Some("en") => "en",
        _ => crate::i18n::UiLanguage::from_os().code(),
    };
    let dir = app
        .path()
        .resource_dir()
        .map_err(|e| e.to_string())?
        .join("dictation");
    let _permit = INFERENCE.try_acquire().map_err(|_| "busy")?;
    validate_pcm(pcm)?;
    let models = state.dirs().models_dir();
    tokio::time::timeout(
        Duration::from_secs(180),
        recognize(&dir, &models, language, pcm),
    )
    .await
    .map_err(|_| "timeout")?
    .map_err(|e| e.to_string())
}

fn validate_pcm(pcm: &[u8]) -> Result<(), String> {
    if pcm.is_empty() || pcm.len() % 2 != 0 || pcm.len() > 32000 * 120 {
        return Err("invalid duration".into());
    }
    Ok(())
}

fn encode_wav(pcm: &[u8]) -> Vec<u8> {
    let size = pcm.len() as u32;
    let mut wav = Vec::with_capacity(pcm.len() + 44);
    wav.extend(b"RIFF");
    wav.extend((36 + size).to_le_bytes());
    wav.extend(b"WAVEfmt ");
    wav.extend(16u32.to_le_bytes());
    wav.extend([1, 0, 1, 0]);
    wav.extend(16000u32.to_le_bytes());
    wav.extend(32000u32.to_le_bytes());
    wav.extend([2, 0, 16, 0]);
    wav.extend(b"data");
    wav.extend(size.to_le_bytes());
    wav.extend(pcm);
    wav
}

async fn recognize(
    dir: &Path,
    models: &Path,
    language: &str,
    pcm: &[u8],
) -> std::io::Result<String> {
    let prompt = if language == "ko" {
        "스타크래프트 유닛과 트리거, 로케이션. EUD, epScript, eudplib, CreateUnit, SetDeaths, EUDVariable, CUnit, EPD."
    } else {
        "StarCraft units, triggers and locations. EUD, epScript, eudplib, CreateUnit, SetDeaths, EUDVariable, CUnit, EPD."
    };
    let gpu_dir = dir.join("vulkan");
    let mut gpu = Command::new(gpu_dir.join("dictation-vulkan.exe"));
    gpu.current_dir(models).args([language, prompt]);
    let timeout = Duration::from_secs(20 + pcm.len() as u64 / 32000);
    let mut cmd = Command::new(dir.join("whisper-cli.exe"));
    // A non-dash output stem enables the stdout segment callback for stdin on Windows.
    cmd.current_dir(models).args([
        "-m",
        crate::bootstrap::WHISPER_MODEL_FILENAME,
        "-l",
        language,
        "-nt",
        "-np",
        "-t",
        "8",
        "-bs",
        "1",
        "-bo",
        "1",
        "--prompt",
        prompt,
        "-of",
        "transcript",
        "-f",
        "-",
    ]);
    recognize_with_fallback(gpu, cmd, pcm, timeout).await
}

async fn recognize_with_fallback(
    gpu: Command,
    cpu: Command,
    pcm: &[u8],
    timeout: Duration,
) -> std::io::Result<String> {
    match tokio::time::timeout(timeout, run_engine(gpu, pcm)).await {
        Ok(Ok(text)) => return Ok(text),
        Ok(Err(error)) => eprintln!("Vulkan dictation failed ({error}), retrying on CPU"),
        Err(_) => eprintln!("Vulkan dictation timed out, retrying on CPU"),
    }
    run_engine(cpu, &encode_wav(pcm)).await
}

async fn run_engine(mut cmd: Command, audio: &[u8]) -> std::io::Result<String> {
    #[cfg(windows)]
    cmd.creation_flags(0x08000000);
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    child.stdin.take().unwrap().write_all(audio).await?;
    let output = child.wait_with_output().await?;
    if !output.status.success() {
        return Err(std::io::Error::other(format!(
            "Whisper exited with {}",
            output.status
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    fn echo_backend(label: &str) -> Command {
        let mut command = Command::new("cmd.exe");
        command.args(["/d", "/c", &format!("set /p data= & echo {label}")]);
        command
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn dictation_prefers_vulkan_and_retries_on_cpu() {
        let pcm = b"audio\n";
        let timeout = Duration::from_secs(5);
        let result =
            recognize_with_fallback(echo_backend("gpu"), echo_backend("cpu"), pcm, timeout).await;
        assert_eq!(result.unwrap(), "gpu");
        let mut failed = Command::new("cmd.exe");
        failed.args(["/d", "/c", "exit 4"]);
        for gpu in [failed, Command::new("missing-dictation-test.exe")] {
            let result = recognize_with_fallback(gpu, echo_backend("cpu"), pcm, timeout).await;
            assert_eq!(result.unwrap(), "cpu");
        }
    }

    #[test]
    fn dictation_wav_is_mono_pcm16() {
        assert!(validate_pcm(&[]).is_err());
        assert!(validate_pcm(&[0]).is_err());
        assert!(validate_pcm(&vec![0; 32000 * 120 + 2]).is_err());
        let wav = encode_wav(&[1, 2, 3, 4]);
        assert_eq!(&wav[24..28], &16000u32.to_le_bytes());
        assert_eq!(&wav[40..], &[4, 0, 0, 0, 1, 2, 3, 4]);
    }
}
