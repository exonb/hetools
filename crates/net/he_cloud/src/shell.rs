//! Make a directory known to the system and to the Explorer (its place at the left, the signs beside the files, "always keep", "free
//! up space"). Only a Windows Runtime class does that, and PowerShell, which is always there, can call it.
use std::io;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};

const NO_WINDOW: u32 = 0x0800_0000;

const REGISTER: &str = r#"
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Runtime.WindowsRuntime
[void][Windows.Storage.Provider.StorageProviderSyncRootManager, Windows.Storage.Provider, ContentType = WindowsRuntime]
[void][Windows.Storage.Provider.StorageProviderSyncRootInfo, Windows.Storage.Provider, ContentType = WindowsRuntime]
[void][Windows.Storage.StorageFolder, Windows.Storage, ContentType = WindowsRuntime]
$task = [System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object { $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1' } | Select-Object -First 1
$t = $task.MakeGenericMethod([Windows.Storage.StorageFolder]).Invoke($null, @([Windows.Storage.StorageFolder]::GetFolderFromPathAsync($env:HE_CLOUD_DIR)))
$i = New-Object Windows.Storage.Provider.StorageProviderSyncRootInfo
$i.Id = $env:HE_CLOUD_ID + '!' + [Security.Principal.WindowsIdentity]::GetCurrent().User.Value + '!1'
$i.Path = $t.GetAwaiter().GetResult()
$i.DisplayNameResource = $env:HE_CLOUD_NAME
$i.IconResource = '%SystemRoot%\system32\imageres.dll,-1043'
$i.Version = '1'
$i.HydrationPolicy = 'Partial'
$i.HydrationPolicyModifier = 'AutoDehydrationAllowed'
$i.PopulationPolicy = 'Full'
$i.InSyncPolicy = 'Default'
$i.HardlinkPolicy = 'None'
$i.ShowSiblingsAsGroup = $false
$i.Context = [System.Runtime.InteropServices.WindowsRuntime.WindowsRuntimeBufferExtensions]::AsBuffer([Text.Encoding]::UTF8.GetBytes($env:HE_CLOUD_ID))
[Windows.Storage.Provider.StorageProviderSyncRootManager]::Register($i)
"#;

const UNREGISTER: &str = r#"
$ErrorActionPreference = 'Stop'
[void][Windows.Storage.Provider.StorageProviderSyncRootManager, Windows.Storage.Provider, ContentType = WindowsRuntime]
[Windows.Storage.Provider.StorageProviderSyncRootManager]::Unregister($env:HE_CLOUD_ID + '!' + [Security.Principal.WindowsIdentity]::GetCurrent().User.Value + '!1')
"#;

fn run(script: &str, vars: &[(&str, &str)]) -> io::Result<()> {
    let mut c = Command::new("powershell");
    c.args(["-NoProfile", "-NonInteractive", "-Command", script]).envs(vars.iter().copied()).creation_flags(NO_WINDOW).stdin(Stdio::null());
    let o = c.output()?;
    if o.status.success() { Ok(()) } else { Err(io::Error::other(String::from_utf8_lossy(&o.stderr).split_whitespace().collect::<Vec<_>>().join(" "))) }
}

/// `id`: of the program, letters only; `name`: what people read. Again with another directory: that one instead.
pub fn register(dir: &Path, id: &str, name: &str) -> io::Result<()> {
    let dir = std::path::absolute(dir)?;
    run(REGISTER, &[("HE_CLOUD_DIR", &dir.to_string_lossy()), ("HE_CLOUD_ID", id), ("HE_CLOUD_NAME", name)])
}

/// The files that are here become ordinary ones; those that were never fetched go.
pub fn unregister(id: &str) -> io::Result<()> {
    run(UNREGISTER, &[("HE_CLOUD_ID", id)])
}
