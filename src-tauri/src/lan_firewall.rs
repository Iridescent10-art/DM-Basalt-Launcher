 use std::fs;
 use std::process::Command;
use std::os::windows::process::CommandExt;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

 /// Whether `host` indicates a LAN / all-interfaces bind (reachable by other devices).
 pub fn is_lan_host(host: &str) -> bool {
     let h = host.trim();
     !h.is_empty() && h != "127.0.0.1" && h != "localhost" && h != "::1"
 }

 fn allow_rule_name(port: u16) -> String {
     format!("Basalt Engine LAN {}", port)
 }

 /// Non-elevated check: is LAN access for `port` currently OK?
 /// OK = the port allow rule exists+enabled AND there is no enabled broad
 /// (Program=Any & Port=Any) inbound BLOCK rule that would override it.
 fn lan_ok(port: u16) -> bool {
     let name = allow_rule_name(port);
     let script = format!(
         "$a=Get-NetFirewallRule -DisplayName '{n}' -ErrorAction SilentlyContinue;\
$ao=($a -ne $null) -and (\"$($a.Enabled)\" -eq 'True');\
$b=Get-NetFirewallRule -Direction Inbound -Action Block -Enabled True -ErrorAction SilentlyContinue | Where-Object {{ $f=$_ | Get-NetFirewallApplicationFilter; $pf=$_ | Get-NetFirewallPortFilter; ($f.Program -eq 'Any') -and ($pf.LocalPort -eq 'Any') }};\
if ($ao -and -not $b) {{ 'OK' }} else {{ 'FIX' }}",
         n = name
     );
     match Command::new("powershell")
         .args(["-NoProfile", "-Command", &script])
        .creation_flags(CREATE_NO_WINDOW)
         .output()
     {
         Ok(o) => String::from_utf8_lossy(&o.stdout).trim() == "OK",
         Err(_) => false,
     }
 }

 /// Ensure LAN firewall access for `port`. Elevates (single UAC) only when a fix
 /// is actually needed. Returns true if a fix was applied.
 pub fn ensure_lan_firewall(port: u16) -> bool {
     if lan_ok(port) {
         return false;
     }
     let name = allow_rule_name(port);
     let fix = format!(
         r#"$ErrorActionPreference='Continue'
Get-NetFirewallRule -Direction Inbound -Action Block -Enabled True -ErrorAction SilentlyContinue | Where-Object {{ $f=$_ | Get-NetFirewallApplicationFilter; $pf=$_ | Get-NetFirewallPortFilter; ($f.Program -eq 'Any') -and ($pf.LocalPort -eq 'Any') }} | ForEach-Object {{ Set-NetFirewallRule -Name $_.Name -Enabled False }}
if (-not (Get-NetFirewallRule -DisplayName '{n}' -ErrorAction SilentlyContinue)) {{
  New-NetFirewallRule -DisplayName '{n}' -Direction Inbound -Action Allow -Protocol TCP -LocalPort {p} -Profile Any -Enabled True | Out-Null
}} else {{
  Set-NetFirewallRule -DisplayName '{n}' -Enabled True | Out-Null
}}
"#,
         n = name,
         p = port
     );
     let tmp = std::env::temp_dir().join(format!("basalt_lan_fix_{}.ps1", port));
     if fs::write(&tmp, fix).is_err() {
         return false;
     }
     let tmp_str = tmp.to_string_lossy().to_string();
     let _ = Command::new("powershell")
         .args([
             "-NoProfile",
             "-Command",
             &format!(
                "Start-Process powershell -Verb RunAs -WindowStyle Hidden -Wait -ArgumentList '-NoProfile','-ExecutionPolicy','Bypass','-WindowStyle','Hidden','-File','{}'",
                 tmp_str
             ),
         ])
        .creation_flags(CREATE_NO_WINDOW)
         .status();
     let _ = fs::remove_file(&tmp);
     true
 }
