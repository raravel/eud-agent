$ErrorActionPreference = 'Stop'
$env:PSModulePath = "$PSHOME\Modules"
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
try {
    $exe = $env:EUD_CODEX_PATH
    if ([IO.Path]::GetFileName($exe) -in 'codex.cmd', 'codex.ps1', 'codex') {
        $root = Join-Path (Split-Path -Parent $exe) 'node_modules\@openai\codex'
        $arch = if ($env:PROCESSOR_ARCHITECTURE -eq 'ARM64') { 'arm64' } else { 'x64' }
        $cpu = if ($arch -eq 'arm64') { 'aarch64' } else { 'x86_64' }
        $vendor = "vendor\$cpu-pc-windows-msvc"
        $paths = @("$root\node_modules\@openai\codex-win32-$arch\$vendor", "$root\$vendor")
        $exe = $paths | ForEach-Object { "$_\bin\codex.exe"; "$_\codex\codex.exe" } |
            Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } | Select-Object -First 1
    }
    if (!$exe -or [IO.Path]::GetFileName($exe) -ne 'codex.exe') { throw 'codex_exe_missing' }
    $bin = Split-Path -Parent $exe
    $helper = 'codex-windows-sandbox-setup.exe'
    $helpers = @("$bin\$helper", "$(Split-Path -Parent $bin)\codex-resources\$helper") |
        Where-Object { Test-Path -LiteralPath $_ -PathType Leaf }
    if (!$helpers) { throw 'sandbox_helper_missing' }
    foreach ($file in @($exe) + @($helpers)) {
        $signature = Get-AuthenticodeSignature -LiteralPath $file
        if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Subject -notmatch '(^|, )O="OpenAI OpCo, LLC"(,|$)') {
            throw 'codex_signature_invalid'
        }
    }
    $arguments = 'sandbox setup --elevated --current-user --codex-home "' + $env:CODEX_HOME + '"'
    $process = Start-Process -FilePath $exe -ArgumentList $arguments -Verb RunAs -Wait -PassThru -WindowStyle Hidden
    if ($process.ExitCode -ne 0) { throw "sandbox setup exit $($process.ExitCode)" }
} catch {
    if ($_.Exception.NativeErrorCode -eq 1223 -or $_.Exception.InnerException.NativeErrorCode -eq 1223 -or
        $_.Exception.Message -match 'operation was cancel(l)?ed by the user|사용자가 작업을 취소') {
        Write-Output 'uac_cancelled'
    } else {
        Write-Output $_.Exception.Message
    }
    exit 1
}
