<#
.SYNOPSIS
    Pre-release verification gate. Run this BEFORE every `gh release create`.

.DESCRIPTION
    Why this exists: v1.1.6 shipped a JavaScript SyntaxError that left the entire
    client dead - every function undefined, the UI a static HTML shell - and the
    "verification" done before publishing it looked like it passed, because the
    assertions being made (`hasCfgModelSelection`, `ctx ?`, `separateEffortSelect`)
    are also true of the static HTML. `cargo test` could not catch it: app.js is
    `include_str!`'d, so Rust never parses it.

    So this gate is deliberately split:

      PART A - the app must actually BOOT. The only JavaScript engine available in
               this environment is the browser, so the boot check is manual and
               MANDATORY (documented below as a checklist item). Nothing below is
               believed until it passes.

      PART B - every feature exercised over HTTP against a real server, with the
               provider configured, and each assertion naming what it proved.

    Run from the repo root. Exits non-zero on the first failed assertion, so it can
    gate a release in CI or by hand.
#>
param(
    [Parameter(Mandatory=$true)][string]$Bin,
    [int]$Port = 8399,
    [string]$WorkDir,
    [switch]$SkipPartB
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
if (-not $WorkDir) { $WorkDir = Join-Path $env:TEMP "harness-prerelease-$Port" }
$sb = Join-Path $WorkDir 'sb'
$log = Join-Path $WorkDir 'server.log'
$db = Join-Path $WorkDir 'harness.db'

$failed = 0
$passed = 0
function Ok($name)   { $script:passed++; Write-Host "  PASS  $name" -ForegroundColor Green }
function Bad($name, $detail) {
    $script:failed++
    Write-Host "  FAIL  $name" -ForegroundColor Red
    if ($detail) { Write-Host "        $detail" -ForegroundColor DarkYellow }
}
function Section($t) { Write-Host "" ; Write-Host "== $t ==" -ForegroundColor Cyan }

function Req($method, $path, $bodyObj) {
    $out = Join-Path $WorkDir 'resp.json'
    $args = @('-s','-o',$out,'-w','%{http_code}','-X',$method,"http://127.0.0.1:$Port$path")
    if ($bodyObj) {
        $bf = Join-Path $WorkDir 'body.json'
        [System.IO.File]::WriteAllText($bf, ($bodyObj | ConvertTo-Json -Depth 12 -Compress), (New-Object System.Text.UTF8Encoding($false)))
        $args += @('-H','Content-Type: application/json','--data',"@$bf")
    }
    $code = & curl.exe @args 2>$null
    $raw = [System.IO.File]::ReadAllText($out)
    $parsed = $null
    try { $parsed = $raw | ConvertFrom-Json -ErrorAction Stop } catch { $parsed = $null }
    return @{ code = [int]$code; raw = $raw; json = $parsed }
}

# ---------------------------------------------------------------- boot a server
Remove-Item -Recurse -Force $WorkDir -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force -Path $sb | Out-Null
if (-not (Test-Path $Bin)) { Write-Host "missing binary: $Bin" -ForegroundColor Red; exit 1 }

$proc = Start-Process -FilePath $Bin -ArgumentList '--port',"$Port",'--sandbox',$sb,'--db',$db `
    -PassThru -WindowStyle Hidden -RedirectStandardOutput $log -RedirectStandardError (Join-Path $WorkDir 'err.log')
try {
    $up = $false
    for ($i=0; $i -lt 60; $i++) {
        Start-Sleep -Milliseconds 500
        if (Test-NetConnection -ComputerName 127.0.0.1 -Port $Port -InformationLevel Quiet -WarningAction SilentlyContinue 2>$null) { $up = $true; break }
    }
    if (-not $up) { Write-Host "server never came up on $Port" -ForegroundColor Red; exit 1 }
    Start-Sleep -Seconds 2

    Section "A. static assets and the app shell"
    $html = Req 'GET' '/'
    if ($html.code -eq 200 -and $html.raw.Length -gt 50000) { Ok "GET / serves the full index.html ($($html.raw.Length) bytes)" }
    else { Bad "GET /" "code $($html.code), $($html.raw.Length) bytes" }

    $js = Req 'GET' '/static/app.js'
    if ($js.code -eq 200) { Ok "GET /static/app.js serves app.js ($($js.raw.Length) bytes)" }
    else { Bad "GET /static/app.js" "code $($js.code)" }
    # A zero- or tiny-length body means the asset pipeline is broken.
    if ($js.raw.Length -gt 200000) { Ok "app.js is complete (not truncated)" } else { Bad "app.js length" "$($js.raw.Length) bytes" }
    # Every top-level function the UI depends on to boot must be present as text.
    foreach ($fn in @('function loadConfig','function updateComposerReadiness','function refreshComposerReadiness','function renderContextBudget','function initCombobox','function updateModelPillDisplay')) {
        if ($js.raw.Contains($fn)) { Ok "app.js defines $fn" } else { Bad "app.js missing $fn" }
    }
    $css = Req 'GET' '/static/style.css'
    if ($css.code -eq 200 -and $css.raw.Length -gt 50000) { Ok "GET /static/style.css ($($css.raw.Length) bytes)" }
    else { Bad "GET /static/style.css" "code $($css.code), $($css.raw.Length) bytes" }

    Section "B. onboarding and configuration"
    $ob = Req 'GET' '/api/onboarding'
    if ($ob.code -eq 200) { Ok "GET /api/onboarding (onboarded=$($ob.json.onboarded))" } else { Bad "GET /api/onboarding" "code $($ob.code)" }

    $comp = Req 'POST' '/api/onboarding/complete' @{ skipped = $true }
    if ($comp.code -eq 200) { Ok "POST /api/onboarding/complete" } else { Bad "onboarding complete" "code $($comp.code)" }

    Section "C. provider, model list and readiness"
    $cfg = Req 'GET' '/api/config'
    if ($cfg.code -ne 200) { Bad "GET /api/config" "code $($cfg.code)"; return }
    Ok "GET /api/config"

    # Configure a provider through the real path and confirm readiness flips.
    $prov = @{ id='prerelease-probe'; name='Probe'; api_base='http://127.0.0.1:8410/v1'; api_key='sk-stub'
               default_model='stub/beta-2'; is_active=$true; enabled=$true }
    $cfg.json | Add-Member -NotePropertyName custom_providers -NotePropertyValue @($prov) -Force
    $cfg.json | Add-Member -NotePropertyName provider -NotePropertyValue 'prerelease-probe' -Force
    $cfg.json | Add-Member -NotePropertyName model -NotePropertyValue 'stub/beta-2' -Force
    $save = Req 'POST' '/api/config' $cfg.json
    if ($save.code -eq 200) { Ok "POST /api/config stores the provider" } else { Bad "POST /api/config" "code $($save.code)" }

    $act = Req 'POST' '/api/providers/active' @{ provider_id = 'prerelease-probe' }
    if ($act.code -eq 200 -and $act.json.api_base -like '*8410*') { Ok "POST /api/providers/active sets api_base" }
    else { Bad "activate provider" "code $($act.code), base=$($act.json.api_base)" }

    $st = Req 'GET' '/api/security/status'
    if ($st.json.provider_configured -eq $true) { Ok "provider_configured is true (the composer must be live)" }
    else { Bad "provider_configured" "$($st.raw)" }

    $rm = Req 'POST' '/api/models/remote' @{ api_base='http://127.0.0.1:8410/v1'; api_key='sk-stub' }
    if ($rm.code -eq 200 -and @($rm.json).Count -gt 0) { Ok "POST /api/models/remote lists $(@($rm.json).Count) models" }
    else { Bad "POST /api/models/remote" "code $($rm.code)" }

    $all = Req 'GET' '/api/models/all'
    if ($all.code -eq 200) {
        # No model may state a context window nobody reported.
        $lied = @($all.json) | Where-Object { $_.max_context_tokens -ne $null -and $_.max_context_tokens -ne 0 }
        if (@($lied).Count -eq 0) { Ok "/api/models/all reports max_context_tokens: null (no invented windows)" }
        else { Bad "context honesty" "$(@($lied).Count) models state a window: $(($lied | Select-Object -First 3).id -join ', ')" }
    } else { Bad "GET /api/models/all" "code $($all.code)" }

    Section "D. sessions and the tool surfaces"
    $s = Req 'POST' '/api/sessions/create' @{}
    $sid = $s.json.id
    if ($s.code -eq 200 -and $sid) { Ok "POST /api/sessions/create ($sid)" } else { Bad "create session" "code $($s.code)" }

    $h = Req 'GET' "/api/sessions/$sid/history"
    if ($h.code -eq 200) { Ok "GET /api/sessions/:id/history" } else { Bad "session history" "code $($h.code)" }

    $ws = Req 'GET' '/api/workspace/tree'
    if ($ws.code -eq 200) { Ok "GET /api/workspace/tree" } else { Bad "workspace tree" "code $($ws.code)" }

    Section "E. every error must be JSON with a message"
    $checks = @(
        @{ m='POST'; p='/api/providers/active'; b=@{provider_id='nope'}; want=404 }
        @{ m='POST'; p="/api/sessions/$sid/subagents/nope/stop"; b=@{}; want=404 }
        @{ m='GET';  p='/api/sessions/nope/swarm'; want=404 }
        @{ m='GET';  p='/api/sessions/nope/queue'; want=404 }
        @{ m='GET';  p='/api/servers/nope/health'; want=404 }
        @{ m='POST'; p='/api/server/runs/nope/stop'; b=@{}; want=404 }
        @{ m='GET';  p='/api/server/runs/nope/events'; want=404 }
        @{ m='DELETE'; p='/api/mcp/nope'; want=404 }
        @{ m='DELETE'; p='/api/automations/nope'; want=404 }
        @{ m='POST'; p='/api/nope'; b=@{}; want=404 }          # router 404
        @{ m='GET';  p='/api/projects/nope/active'; want=405 } # router 405
        @{ m='POST'; p='/api/metrics'; b=@{}; want=405 }        # router 405
    )
    foreach ($c in $checks) {
        $r = Req $c.m $c.p $c.b
        $msg = if ($r.json) { $r.json.error } else { $null }
        if ($r.code -eq $c.want -and $msg -and "$msg".Trim().Length -gt 0) {
            Ok "$($c.m) $($c.p) -> $($r.code) `"$msg`""
        } else {
            Bad "$($c.m) $($c.p)" "code $($r.code) (want $($c.want)), body: $($r.raw)"
        }
    }
    # and the extractor's own rejection
    $r = Req 'POST' '/api/providers/active' $null
    if ($r.json.error) { Ok "malformed JSON body -> JSON error" } else { Bad "malformed body" $r.raw }

    Section "F. reparse points are refused everywhere"
    $room = Join-Path $sb 'room'
    New-Item -ItemType Directory -Force -Path $room | Out-Null
    $pj = Req 'POST' '/api/projects' @{ name='Room'; path=$room; set_active=$true }
    if ($pj.code -eq 200) { Ok "a real project folder is granted" } else { Bad "grant folder" "code $($pj.code)" }
    # Replace it with a junction to OUTSIDE the floor, exactly the CRITICAL shape.
    $outside = Join-Path $WorkDir 'outside'
    New-Item -ItemType Directory -Force -Path $outside | Out-Null
    [System.IO.File]::WriteAllText((Join-Path $outside 'canary.txt'), 'outside')
    cmd /c rmdir /s /q "$room" 2>&1 | Out-Null
    cmd /c mklink /J "$room" "$outside" | Out-Null
    foreach ($u in @("/api/workspace/file?path=$($room -replace '\\','/')/canary.txt","/api/filesystem/browse?path=$($room -replace '\\','/')","/api/workspace/tree?path=$($room -replace '\\','/')")) {
        $r = Req 'GET' $u
        if ($r.code -eq 403) { Ok "GET $u -> 403" } else { Bad "junction escape" "GET $u -> $($r.code) $($r.raw)" }
    }
    if (Test-Path (Join-Path $outside 'canary.txt')) { Ok "the outside-of-floor canary survived" } else { Bad "canary" "the out-of-floor file was touched" }

    Section "G. the update-downgrade guard"
    $pin = Req 'POST' '/api/security/update-pin' @{ pin = '1.0.0' }
    if ($pin.code -eq 200) { Ok "pin can be set to an older version" } else { Bad "set pin" "code $($pin.code)" }
    $apply = Req 'POST' '/api/update/apply' @{}
    if ($apply.code -eq 403 -and $apply.json.error -like '*downgrade*') { Ok "apply refuses a downgrade: $($apply.json.error)" }
    else { Bad "downgrade guard" "code $($apply.code) $($apply.raw)" }

    Section "H. MCP child must not inherit the harness's own credentials"
    $probePs = '$k=[Environment]::GetEnvironmentVariables().Keys; Set-Content -Path "' + (Join-Path $WorkDir 'child-env.txt') + '" -Value (($k | Sort-Object) -join ",")'
    $mcpObj = @{ id='prerelease-mcp'; name='Probe'; transport='stdio'; command='powershell.exe'
                 args=@('-NoProfile','-Command',$probePs); enabled=$true }
    $mcpSave = Req 'POST' '/api/mcp' $mcpObj
    if ($mcpSave.code -eq 200) { Ok "a stdio MCP entry can be registered" } else { Bad "register mcp" "code $($mcpSave.code) $($mcpSave.raw)" }
    $env:PRERELEASE_SECRET = 'canary-value'
    $mcpTest = Req 'POST' '/api/mcp/prerelease-mcp/test' @{}
    Start-Sleep -Seconds 5
    $envFile = Join-Path $WorkDir 'child-env.txt'
    if (Test-Path $envFile) {
        $keys = [System.IO.File]::ReadAllText($envFile)
        if ($keys -like '*PRERELEASE_SECRET*') { Bad "mcp env" "the child inherited PRERELEASE_SECRET" }
        else { Ok "the child did not inherit PRERELEASE_SECRET" }
        if ($keys -like '*PATH*' -and $keys -like '*USERPROFILE*') { Ok "the child still has PATH and USERPROFILE (legit servers keep working)" }
        else { Bad "mcp env too narrow" "no PATH/USERPROFILE in the child: $($keys.Substring(0,[Math]::Min(200,$keys.Length)))" }
    } else { Bad "mcp probe" "no child env file written" }
    Remove-Item Env:\PRERELEASE_SECRET
}
finally {
    if ($proc -and -not $proc.HasExited) { Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue }
}

Write-Host ""
Write-Host "==================================================" -ForegroundColor Cyan
Write-Host " PART B: $passed passed, $failed failed" -ForegroundColor $(if ($failed) { 'Red' } else { 'Green' })
Write-Host "==================================================" -ForegroundColor Cyan
Write-Host @"

  PART A - MANUAL, MANDATORY, DO THIS BEFORE RELEASING:

  1. Start a release/server binary and open it in the desktop browser.
  2. Open DevTools console. It MUST BE EMPTY - no errors, no red lines.
  3. In the console run:
        typeof loadConfig          -> "function"
        typeof currentConfig       -> "object"
        typeof renderContextBudget -> "function"
        typeof initCombobox        -> "function"
     If any of these is "undefined", app.js failed to parse: the whole UI is a
     static HTML shell and every other check above passes anyway. DO NOT SHIP.
  4. Walk it as a user: send a prompt, open the model picker (rows and their
     "ctx ?" badges), open Settings > AI Providers and pick a thinking level from
     a row's chevron, open and close a modal and press Escape, Tab through it.
  5. Only when 1-4 pass, run: gh release create ...

"@ -ForegroundColor Yellow
if ($failed) { exit 1 }
exit 0
</content>
</invoke>