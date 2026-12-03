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

    Round 13 added the two features Part B originally missed entirely: a real git
    checkout (so `github_link`'s `git rev-parse` path runs at all), `GET /api/tools`
    (so a dropped registry line cannot pass silently), all four `github-link` kinds,
    and a stub model server that drives the real agent loop through `send_image` -
    including the approval prompt, the published artifact, and the served bytes.
#>
param(
    [Parameter(Mandatory=$true)][string]$Bin,
    # 8711, not the 8399 this used to default to. 8390-8425 and 8500-8502 are
    # bands this machine has leftover system processes listening on, and a gate
    # that binds a port something stale already answers for verifies the WRONG
    # server and reports a pass. `Find-FreePort` probes only the stub; the harness
    # port was assumed, so assume a private one instead.
    [int]$Port = 8711,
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
    # Both timeouts, always. The point of a release gate is that it TERMINATES:
    # a stub that stops answering without closing the connection used to wedge
    # every assertion in `ReadAllText` forever, holding the harness and the stub
    # with it (round-17 red team P2). 30s is far past any local response and
    # still short enough that a wedged gate fails rather than hangs.
    $args = @('-s','-o',$out,'-w','%{http_code}','-X',$method,
              '--connect-timeout','10','--max-time','30',
              "http://127.0.0.1:$Port$path")
    if ($bodyObj) {
        $bf = Join-Path $WorkDir 'body.json'
        [System.IO.File]::WriteAllText($bf, ($bodyObj | ConvertTo-Json -Depth 12 -Compress), (New-Object System.Text.UTF8Encoding($false)))
        $args += @('-H','Content-Type: application/json','--data',"@$bf")
    }
    $code = & curl.exe @args 2>$null
    $raw = if (Test-Path $out) { [System.IO.File]::ReadAllText($out) } else { '' }
    $parsed = $null
    try { $parsed = $raw | ConvertFrom-Json -ErrorAction Stop } catch { $parsed = $null }
    return @{ code = [int]$code; raw = $raw; json = $parsed }
}

# A port the gate can actually bind: probed, not assumed. The gate used to
# hard-code 8419 on the premise that "8410-8418 cannot be bound", which the
# round-17 critic verified stale - 8410 and 8418 were both free. A port is only
# claimed after a liveness check says so, and the first free one wins.
function Find-FreePort([int]$from, [int]$to) {
    for ($p = $from; $p -le $to; $p++) {
        $busy = Get-NetTCPConnection -LocalPort $p -State Listen -ErrorAction SilentlyContinue
        if (-not $busy) {
            # Nothing LISTENING is not the same as nothing holding it: probe the
            # bind itself, which is what the stub will actually attempt.
            $probe = $null
            try {
                $probe = New-Object System.Net.Sockets.TcpListener([System.Net.IPAddress]::Loopback, $p)
                $probe.Start()
                $probe.Stop()
                return $p
            } catch { }
            finally { if ($probe) { try { $probe.Stop() } catch {} } }
        }
    }
    return 0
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

    # The gate owns its own model server. Section C used to assert
    # `POST /api/models/remote` against http://127.0.0.1:8410/v1 - a process
    # the gate does not start and cannot see - so the assertion failed whenever
    # that port was quiet, for reasons that had nothing to do with the harness.
    # The stub port is chosen by trying candidates in turn (round-17 red team P2:
    # 8419 was hard-coded on a stale premise, and a collision killed the stub,
    # which then failed the model assertions with confusing downstream messages).
    # `Find-FreePort` is still used to order the candidates, but a "free" probe
    # is not a promise - this machine's system process holds ports that read as
    # free - so the start-and-verify loop below is what actually decides.
    $stubPort = Find-FreePort 8600 8624
    if ($stubPort -eq 0) {
        Write-Host "the gate found no free port for its model stub (tried 8600-8624)" -ForegroundColor Red
        exit 1
    }
    $stubScript = Join-Path $WorkDir 'prerelease-stub-model.ps1'
    [System.IO.File]::WriteAllText($stubScript, @'
param([int]$Port = 8419, [string]$Image = 'chart.png', [string]$Caption = 'Q4 revenue by region')
$listener = New-Object System.Net.HttpListener
$listener.Prefixes.Add("http://127.0.0.1:$Port/")
$listener.Start()
function Send-Sse($ctx, $payload) {
    $bytes = [System.Text.Encoding]::UTF8.GetBytes("data: $payload`n`n")
    $ctx.Response.ContentType = 'text/event-stream'
    $ctx.Response.OutputStream.Write($bytes, 0, $bytes.Length)
    $ctx.Response.OutputStream.Flush()
}
function Send-Json($ctx, $obj) {
    $bytes = [System.Text.Encoding]::UTF8.GetBytes(($obj | ConvertTo-Json -Compress -Depth 10))
    $ctx.Response.ContentType = 'application/json'
    $ctx.Response.OutputStream.Write($bytes, 0, $bytes.Length)
    $ctx.Response.OutputStream.Flush()
}
while ($true) {
    $ctx = $listener.GetContext()
    $path = $ctx.Request.Url.AbsolutePath
    if ($path -match 'models') {
        Send-Json $ctx @{ object='list'; data=@(@{ id='stub/prerelease-1' }) }
        $ctx.Response.Close()
        continue
    }
    if ($path -notmatch 'chat/completions') {
        Send-Json $ctx @{ ok=$true }
        $ctx.Response.Close()
        continue
    }
    $reader = New-Object System.IO.StreamReader($ctx.Request.InputStream, [System.Text.Encoding]::UTF8)
    $raw = $reader.ReadToEnd()
    if ($raw -notmatch '"role"\s*:\s*"tool"') {
        $args = '{\"path\":\"' + $Image + '\",\"caption\":\"' + $Caption + '\"}'
        $sse = '{"id":"c1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{"role":"assistant"},"finish_reason":null}]}'
        $sseTool = '{"id":"c1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_p_1","type":"function","function":{"name":"send_image","arguments":"' + $args + '"}}]},"finish_reason":null}]}'
        $sseEnd = '{"id":"c1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}'
        Send-Sse $ctx $sse
        Send-Sse $ctx $sseTool
        Send-Sse $ctx $sseEnd
    } else {
        $sse = '{"id":"c2","object":"chat.completion.chunk","choices":[{"index":0,"delta":{"role":"assistant","content":"Here is the chart."},"finish_reason":null}]}'
        $sseEnd = '{"id":"c2","object":"chat.completion.chunk","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}'
        Send-Sse $ctx $sse
        Send-Sse $ctx $sseEnd
    }
    Send-Sse $ctx '[DONE]'
    $ctx.Response.Close()
}
'@, (New-Object System.Text.UTF8Encoding($false)))

    # Start the stub and wait for it to answer, RETRYING on another port when the
    # bind loses a race. A point-in-time "is this port free" check is not a
    # guarantee: this machine has system processes (pid 4) that hold ports in
    # ranges that read as free, so the only proof a port is usable is a stub that
    # actually ANSWERS on it. A stub that dies on bind used to end the gate
    # with a confusing message about model assertions. Every attempt is bounded,
    # and a genuinely stuck stub still fails the gate - it just does so with the
    # right message and after trying every candidate.
    $stub = $null
    $stubReady = $false
    $stubBase = ''
    $probeOut = Join-Path $WorkDir 'probe.json'
    foreach ($candidate in (@($stubPort) + (8600..8624 | Where-Object { $_ -ne $stubPort }))) {
        $stub = Start-Process -FilePath 'powershell.exe' `
            -ArgumentList '-NoProfile','-ExecutionPolicy','Bypass','-File',$stubScript,'-Port',"$candidate",'-Image','chart.png' `
            -PassThru -WindowStyle Hidden -RedirectStandardOutput (Join-Path $WorkDir 'stub.log') -RedirectStandardError (Join-Path $WorkDir 'stub-err.log')
        $stubPort = $candidate
        $stubBase = "http://127.0.0.1:$candidate/v1"
        for ($i=0; $i -lt 24 -and -not $stub.HasExited; $i++) {
            Start-Sleep -Milliseconds 250
            # `-o $null` is DROPPED when it is splatted as an argument (PowerShell
            # removes null entries), so the response body came back on stdout and
            # the status code was never the thing being compared - the probe read
            # "no answer" forever while the stub answered instantly.
            $probeCode = & curl.exe -s -o $probeOut -w '%{http_code}' --connect-timeout 2 --max-time 5 "$stubBase/models" 2>$null
            if ("$probeCode" -eq '200') { $stubReady = $true; break }
        }
        if ($stubReady) { break }
        if ($stub -and -not $stub.HasExited) { Stop-Process -Id $stub.Id -Force -ErrorAction SilentlyContinue }
        $stub = $null
    }
    if (-not $stubReady) {
        Write-Host "the model stub never answered on any of 8600-8624; the gate cannot assert model endpoints" -ForegroundColor Red
        exit 1
    }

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
    $prov = @{ id='prerelease-probe'; name='Probe'; api_base=$stubBase; api_key='sk-stub'
               default_model='stub/prerelease-1'; is_active=$true; enabled=$true }
    $cfg.json | Add-Member -NotePropertyName custom_providers -NotePropertyValue @($prov) -Force
    $cfg.json | Add-Member -NotePropertyName provider -NotePropertyValue 'prerelease-probe' -Force
    $cfg.json | Add-Member -NotePropertyName model -NotePropertyValue 'stub/prerelease-1' -Force
    $save = Req 'POST' '/api/config' $cfg.json
    if ($save.code -eq 200) { Ok "POST /api/config stores the provider" } else { Bad "POST /api/config" "code $($save.code)" }

    $act = Req 'POST' '/api/providers/active' @{ provider_id = 'prerelease-probe' }
    if ($act.code -eq 200 -and $act.json.api_base -like "*$stubPort*") { Ok "POST /api/providers/active sets api_base" }
    else { Bad "activate provider" "code $($act.code), base=$($act.json.api_base)" }

    $st = Req 'GET' '/api/security/status'
    if ($st.json.provider_configured -eq $true) { Ok "provider_configured is true (the composer must be live)" }
    else { Bad "provider_configured" "$($st.raw)" }

    $rm = Req 'POST' '/api/models/remote' @{ api_base=$stubBase; api_key='sk-stub' }
    if ($rm.code -eq 200 -and @($rm.json).Count -gt 0) { Ok "POST /api/models/remote lists $(@($rm.json).Count) models" }
    else { Bad "POST /api/models/remote" "code $($rm.code) $($rm.raw)" }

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

    Section "D2. the round-13 GitHub-link surface (in a real git workspace)"
    # `github_link` shells out to `git rev-parse --show-toplevel`, so without an
    # actual checkout the whole git-resolution path is exercised zero times.
    $gitWs = Join-Path $sb 'gitws'
    New-Item -ItemType Directory -Force -Path $gitWs | Out-Null
    # A real 1x1 PNG so send_image below has a genuine image to publish.
    $png = [byte[]](0x89,0x50,0x4E,0x47,0x0D,0x0A,0x1A,0x0A,0x00,0x00,0x00,0x0D,0x49,0x48,0x44,0x52,
                   0x00,0x00,0x00,0x01,0x00,0x00,0x00,0x01,0x08,0x06,0x00,0x00,0x00,0x1F,0x15,0xC4,
                   0x89,0x00,0x00,0x00,0x0A,0x49,0x44,0x41,0x54,0x78,0x9C,0x63,0x00,0x01,0x00,0x00,
                   0x05,0x00,0x01,0x0D,0x0A,0x2D,0xB4,0x00,0x00,0x00,0x00,0x49,0x45,0x4E,0x44,0xAE,
                   0x42,0x60,0x82)
    [System.IO.File]::WriteAllBytes((Join-Path $gitWs 'chart.png'), $png)
    [System.IO.File]::WriteAllText((Join-Path $gitWs 'notes.md'), "# Notes`r`n`r`n1) first`r`n2) second`r`n3) third`r`n", (New-Object System.Text.UTF8Encoding($false)))
    & git -C $gitWs init -q 2>$null | Out-Null
    & git -C $gitWs config user.email 'gate@example.com' 2>$null | Out-Null
    & git -C $gitWs config user.name 'Gate' 2>$null | Out-Null
    & git -C $gitWs add -A 2>$null | Out-Null
    & git -C $gitWs commit -q -m 'seed' 2>$null | Out-Null
    & git -C $gitWs remote add origin 'https://github.com/owner/harness.git' 2>$null | Out-Null
    & git -C $gitWs branch -M main 2>$null | Out-Null
    $pj2 = Req 'POST' '/api/projects' @{ name='GitWs'; path=$gitWs; set_active=$true }
    if ($pj2.code -eq 200) { Ok 'a git checkout with a GitHub remote is the active project' }
    else { Bad 'grant git workspace' "code $($pj2.code) $($pj2.raw)" }

    # The tools must be ADVERTISED: a dropped `register` line in the registry
    # leaves every other assertion in this gate green.
    $tools = Req 'GET' '/api/tools'
    $byName = @{}
    foreach ($tool in @($tools.json)) { if ($tool -and $tool.name) { $byName[$tool.name] = $tool } }
    foreach ($want in @('github_link','send_image')) {
        if ($byName.ContainsKey($want)) { Ok "GET /api/tools advertises $want" }
        else { Bad "tools missing $want" "$($tools.raw.Substring(0,[Math]::Min(160,$tools.raw.Length)))" }
    }
    if ($byName['github_link'].permission_level -eq 'read_only') { Ok 'github_link is read_only (no prompt to build a URL)' }
    else { Bad 'github_link permission' "$($byName['github_link'].permission_level)" }
    if ($byName['send_image'].permission_level -eq 'workspace_write') { Ok 'send_image is workspace_write (it copies a file)' }
    else { Bad 'send_image permission' "$($byName['send_image'].permission_level)" }
    $kindField = @($byName['github_link'].fields) | Where-Object { $_.name -eq 'kind' }
    if ($kindField -and @($kindField.enum_values).Count -eq 4) { Ok 'github_link advertises all four kind values' }
    else { Bad 'kind enum' 'kind has no enum_values in the schema' }
    $v = Req 'POST' '/api/tools/github_link/validate' @{ kind='nonsense' }
    if ($v.code -eq 400 -or $v.json.error) { Ok 'a bogus kind is rejected before execution' }
    else { Bad 'contract validation' "code $($v.code) $($v.raw)" }

    # Every kind, over the same HTTP surface the UI uses.
    foreach ($c in @(
        @{ p='kind=repo'; want='https://github.com/owner/harness' }
        @{ p='kind=file&path=notes.md'; want='blob/main/notes.md' }
        @{ p='kind=file&path=notes.md&line=3&end_line=6'; want='#L3-L6' }
        @{ p='kind=branch'; want='/tree/main' }
        @{ p='kind=pull_request&number=42'; want='/pull/42' }
    )) {
        $r = Req 'GET' "/api/workspace/github-link?$($c.p)"
        if ($r.code -eq 200 -and $r.json.url -like "*$($c.want)*") { Ok "github-link?$($c.p) -> $($r.json.url)" }
        else { Bad "github-link?$($c.p)" "code $($r.code) $($r.raw)" }
    }
    # The traversal the file viewer's guest refuses, and the non-git workspace
    # the buttons hide themselves on: both are contract, not decoration.
    $r = Req 'GET' '/api/workspace/github-link?kind=file&path=../../../etc/passwd'
    if ($r.code -eq 404 -and $r.json.error -like '*walks above the repository*') { Ok 'github-link refuses a traversal with a message' }
    else { Bad 'github-link traversal' "code $($r.code) $($r.raw)" }
    $plain = Join-Path $sb 'plain'
    New-Item -ItemType Directory -Force -Path $plain | Out-Null
    $null = Req 'POST' '/api/projects' @{ name='Plain'; path=$plain; set_active=$true }
    $r = Req 'GET' '/api/workspace/github-link?kind=repo'
    if ($r.code -eq 404 -and $r.json.error -like '*No git repository*') { Ok 'github-link 404s in a non-git workspace (the buttons hide)' }
    else { Bad 'non-git workspace' "code $($r.code) $($r.raw)" }
    $null = Req 'POST' '/api/projects' @{ name='GitWs'; path=$gitWs; set_active=$true }

    # A positive workspace-file assertion: the three GitHub buttons sit on top
    # of exactly this response, and before this it was only ever asserted as 403.
    $wf = Req 'GET' '/api/workspace/file?path=notes.md'
    if ($wf.code -eq 200 -and $wf.json.language -eq 'markdown' -and $wf.json.is_binary -eq $false -and $wf.json.size_bytes -gt 0) {
        Ok "GET /api/workspace/file renders a real file (language=$($wf.json.language), $($wf.json.size_bytes) bytes)"
    } else { Bad 'workspace file' "code $($wf.code) $($wf.raw)" }

    Section "D3. send_image end to end through the real agent loop"
    # The stub was written and started before Section A, so the whole gate is
    # hermetic from the first assertion to the last.
    try {
        $cfg2 = Req 'GET' '/api/config'
        $prov2 = @{ id='prerelease-stub'; name='Stub'; api_base="http://127.0.0.1:$stubPort/v1"; api_key='sk-stub'
                   default_model='stub/prerelease-1'; is_active=$true; enabled=$true }
        $cfg2.json | Add-Member -NotePropertyName custom_providers -NotePropertyValue @($prov2) -Force
        $cfg2.json | Add-Member -NotePropertyName provider -NotePropertyValue 'prerelease-stub' -Force
        $cfg2.json | Add-Member -NotePropertyName model -NotePropertyValue 'stub/prerelease-1' -Force
        $cfg2.json | Add-Member -NotePropertyName mock_mode -NotePropertyValue $false -Force
        $save2 = Req 'POST' '/api/config' $cfg2.json
        if ($save2.code -eq 200) { Ok 'a provider is pointed at the release-gate stub' }
        else { Bad 'point provider at stub' "code $($save2.code) $($save2.raw)" }

        $s2 = Req 'POST' '/api/sessions/create' @{}
        $sid2 = $s2.json.id
        if (-not ($s2.code -eq 200 -and $sid2)) { Bad 'create a session for the tool run' "code $($s2.code)"; return }
        $msg = Req 'POST' "/api/sessions/$sid2/message" @{ content = 'Show me the sales chart.' }
        if ($msg.code -eq 200) { Ok 'POST /api/sessions/:id/message starts a turn' }
        else { Bad 'send a message' "code $($msg.code) $($msg.raw)" }

        # send_image is workspace_write, so the turn stops at a prompt. That is
        # the shipped behaviour, not a failure: approve it through the real
        # endpoint, which also proves the prompt is answerable and the card's
        # description reaches the client.
        $perm = $null
        for ($i=0; $i -lt 40; $i++) {
            Start-Sleep -Milliseconds 500
            $h2 = Req 'GET' "/api/sessions/$sid2/history"
            if ($h2.code -ne 200) { continue }
            $perm = @($h2.json | Where-Object {
                $_.type -eq 'PermissionRequested' -and $_.data.tool -eq 'send_image'
            })[0]
            if ($perm) { break }
        }
        if (-not $perm) {
            Bad 'send_image raised a permission prompt' 'no PermissionRequested for send_image in the history'
        } else {
            $described = "$($perm.data.description)"
            if ($described -like '*Send image to the user*' -and $described -like '*chart.png*') {
                Ok "the prompt names the image and its caption: $described"
            } else { Bad 'prompt description' "$described" }
            $dec = Req 'POST' "/api/permissions/$($perm.data.perm_id)/decision" @{ approved = $true; always_allow = $false }
            if ($dec.code -eq 200) { Ok 'POST /api/permissions/:id/decision approves the send' }
            else { Bad 'approve the send' "code $($dec.code) $($dec.raw)" }
        }

        $art = $null
        for ($i=0; $i -lt 60; $i++) {
            Start-Sleep -Milliseconds 500
            $h2 = Req 'GET' "/api/sessions/$sid2/history"
            if ($h2.code -ne 200) { continue }
            $art = @($h2.json | Where-Object { $_.type -eq 'ArtifactCreated' -and $_.data.kind -eq 'image' })[0]
            if ($art) { break }
        }
        if (-not $art) { Bad 'send_image produced an ArtifactCreated event' 'no kind=image event in the session history' }
        else {
            Ok "send_image published $($art.data.path) through the artifact channel"
            if ($art.data.path -like '.harness_artifacts/*') { Ok "the artifact landed inside .harness_artifacts/ ($($art.data.path))" }
            else { Bad 'artifact path' "$($art.data.path) is not under .harness_artifacts/" }
            $imgUrl = $art.data.path -replace '^\.harness_artifacts/','/api/artifacts/'
            # Build the URL in its own statement: `Req 'GET' "$a" + "?x=1"` is
            # parsed as THREE arguments in argument mode, and this assertion
            # silently 404'd on a URL with no session_id because of it.
            $artifactUrl = "$imgUrl" + "?session_id=$sid2"
            $a = Req 'GET' $artifactUrl
            if ($a.code -eq 200 -and $a.raw.Length -gt 0 -and $a.raw.Length -lt 4096) {
                Ok "GET $imgUrl serves the published image ($($a.raw.Length) bytes)"
                $hdrs = (& curl.exe -s -D - -o NUL ("http://127.0.0.1:$Port" + "$artifactUrl") 2>$null | Out-String)
                if ("$hdrs" -match 'content-type:\s*image/png' -and "$hdrs" -match 'x-content-type-options:\s*nosniff' -and "$hdrs" -match 'content-security-policy:.*img-src') {
                    Ok 'the served image carries image/png + nosniff + an image-only CSP'
                } else { Bad 'artifact headers' "$hdrs" }
            } else { Bad "GET $imgUrl" "code $($a.code), $($a.raw.Length) bytes" }
        }
    } finally {
        if ($stub -and -not $stub.HasExited) { Stop-Process -Id $stub.Id -Force -ErrorAction SilentlyContinue }
    }

    # The sniffer, not the extension, decides: a script wearing .png is refused.
    [System.IO.File]::WriteAllText((Join-Path $gitWs 'shell.png'), "#!/bin/sh`nrm -rf /`n", (New-Object System.Text.UTF8Encoding($false)))
    $stub2 = Start-Process -FilePath 'powershell.exe' `
        -ArgumentList '-NoProfile','-ExecutionPolicy','Bypass','-File',$stubScript,'-Port',"$stubPort",'-Image','shell.png','-Caption','not really a picture' `
        -PassThru -WindowStyle Hidden -RedirectStandardOutput (Join-Path $WorkDir 'stub2.log') -RedirectStandardError (Join-Path $WorkDir 'stub2-err.log')
    try {
        $s3 = Req 'POST' '/api/sessions/create' @{}
        $sid3 = $s3.json.id
        $msg3 = Req 'POST' "/api/sessions/$sid3/message" @{ content = 'Show me that other file.' }
        if ($msg3.code -ne 200) { Bad 'send the second message' "code $($msg3.code)" }
        $perm3 = $null
        for ($i=0; $i -lt 40; $i++) {
            Start-Sleep -Milliseconds 500
            $h3 = Req 'GET' "/api/sessions/$sid3/history"
            if ($h3.code -ne 200) { continue }
            $perm3 = @($h3.json | Where-Object {
                $_.type -eq 'PermissionRequested' -and $_.data.tool -eq 'send_image'
            })[0]
            if ($perm3) { break }
        }
        if (-not $perm3) { Bad 'the second turn prompted' 'no prompt for send_image on the script file' }
        else {
            # Approve it: the sniffer can only refuse once the tool actually
            # runs, and it runs after the approval.
            $null = Req 'POST' "/api/permissions/$($perm3.data.perm_id)/decision" @{ approved = $true; always_allow = $false }
        }
        $refused = $null
        for ($i=0; $i -lt 40; $i++) {
            Start-Sleep -Milliseconds 500
            $h3 = Req 'GET' "/api/sessions/$sid3/history"
            if ($h3.code -ne 200) { continue }
            $refused = @($h3.json | Where-Object {
                $_.type -eq 'ToolCallFinished' -and $_.data.tool -eq 'send_image' -and $_.data.success -eq $false
            })[0]
            if ($refused) { break }
        }
        if ($refused) { Ok "a script named .png is refused: $("$($refused.data.output)".Replace("`n",' '))" }
        else { Bad 'send_image sniffer' 'a script wearing a .png name was not refused' }
    } finally {
        if ($stub2 -and -not $stub2.HasExited) { Stop-Process -Id $stub2.Id -Force -ErrorAction SilentlyContinue }
    }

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

    # ==================================================================
    # I. THE OWNER DOOR - generated locally, one-time use, redeemed locally
    #
    # THIS SECTION MUST STAY LAST. Redeeming a code creates the `owner`
    # account, which flips the install from single-user local mode into
    # account mode: every request that previously resolved to
    # `LocalTrusted` now resolves to `Anonymous` without a credential.
    # Sections A-H depend on the install being in local mode, so running
    # this before them would starve them all of `LocalTrusted` and fail
    # assertions that have nothing to do with the owner code.
    #
    # The properties under test are the ones the operator asked for:
    #   1. NOTHING exists until an operator generates a code ON THE MACHINE.
    #      A fresh install has no owner credential at rest at all.
    #   2. A code is SINGLE-USE. A second redemption of the same digits is
    #      refused, so a leaked code buys one session rather than unlimited.
    #   3. A failed attempt does NOT consume a live code.
    # ==================================================================
    Section "I. the owner door is generated locally and is single-use"

    # 1. A fresh install holds NO owner credential. Not "one is minted at
    #    boot" - there is nothing at rest.
    $r = Req 'GET' '/api/auth/owner-code'
    if ($r.code -eq 200 -and $r.json.exists -eq $false -and $null -eq $r.json.code) {
        Ok "a fresh install has no owner code at rest"
    } else { Bad "fresh install must hold no code" "code $($r.code), body: $($r.raw)" }

    $r = Req 'GET' '/api/auth/setup'
    if ($r.json.owner_code -eq $false) {
        Ok "the setup probe does not advertise a code that does not exist"
    } else { Bad "setup probe" "owner_code should be false, body: $($r.raw)" }

    # 2. With no code in existence, a redemption attempt is one opaque
    #    refusal. The message must not distinguish "no code exists" from
    #    "wrong digits", or the endpoint is an oracle.
    $r = Req 'POST' '/api/auth/owner' @{ code = '123456789012345678901234' }
    if ($r.code -eq 401 -and "$($r.json.error)".Length -gt 0) {
        Ok "redeeming when no code exists -> 401 with one message"
    } else { Bad "redemption with no code" "code $($r.code), body: $($r.raw)" }

    # 3. The operator generates one, locally. The response carries the
    #    plaintext exactly once; it is never stored.
    $g = Req 'POST' '/api/auth/owner-code/generate' @{}
    $gen = "$($g.json.code)"
    if ($g.code -eq 200 -and $gen.Length -eq 24 -and $gen -match '^\d{24}$') {
        Ok "generating locally issues 24 decimal digits, shown once"
    } else { Bad "generate" "code $($g.code), body: $($g.raw)" }

    # 4. The local display channel can now show the outstanding code.
    $r = Req 'GET' '/api/auth/owner-code'
    if ($r.code -eq 200 -and $r.json.exists -eq $true -and "$($r.json.code)" -eq $gen) {
        Ok "the local display channel shows the one outstanding code"
    } else { Bad "display" "code $($r.code), body: $($r.raw)" }

    # 5. Redeem it: a real session for the owner account.
    $r = Req 'POST' '/api/auth/owner' @{ code = $gen }
    $tok = "$($r.json.token)"
    if ($r.code -eq 200 -and $tok.Length -gt 0 -and $r.json.account.username -eq 'owner') {
        Ok "the code redeems into an owner session"
    } else { Bad "redeem" "code $($r.code), body: $($r.raw)" }

    if ($tok) {
        $out2 = Join-Path $WorkDir 'me.json'
        $mecode = [int]"$(& curl.exe -s -o $out2 -w '%{http_code}' -H "Authorization: Bearer $tok" "http://127.0.0.1:$Port/api/auth/me")"
        $mejson = $null
        try { $mejson = [System.IO.File]::ReadAllText($out2) | ConvertFrom-Json } catch {}
        if ($mecode -eq 200 -and $mejson.username -eq 'owner' -and $mejson.role -eq 'admin') {
            Ok "that session authenticates as owner/admin"
        } else { Bad "owner session auth" "code $mecode, body: $(([System.IO.File]::ReadAllText($out2)))" }
    }

    # 6. THE ONE-TIME-USE ASSERTION. The same digits, presented again, must
    #    be refused. This is what separates a bootstrap credential from a
    #    standing one, and it is the assertion that catches the
    #    verify-then-delete being split back into two steps.
    $r = Req 'POST' '/api/auth/owner' @{ code = $gen }
    if ($r.code -eq 401) {
        Ok "the same code is refused a second time - single use"
    } else { Bad "single use" "a redeemed code was accepted again (code $($r.code), $($r.raw))" }

    # 7. And the display channel stops advertising a dead code.
    $r = Req 'GET' '/api/auth/owner-code'
    if ($r.code -eq 200 -and $r.json.exists -eq $false) {
        Ok "no outstanding code remains after a redemption"
    } else { Bad "display after redeem" "code $($r.code), body: $($r.raw)" }

    # 8. A wrong code must not burn a live one.
    $g2 = Req 'POST' '/api/auth/owner-code/generate' @{}
    $gen2 = "$($g2.json.code)"
    $wrong = Req 'POST' '/api/auth/owner' @{ code = '999999999999999999999999' }
    $r = Req 'POST' '/api/auth/owner' @{ code = $gen2 }
    if ($wrong.code -eq 401 -and $r.code -eq 200) {
        Ok "a failed attempt does not consume the outstanding code"
    } else { Bad "wrong code burned a live one" "wrong=$($wrong.code) then real=$($r.code)" }

    # ==================================================================
    # J. REFERENCE TOKENS - a bounded invitation
    #
    # Also runs LAST-plus-one, because section I created the `owner` account and
    # flipped the install out of single-user mode: from here on every request
    # needs a credential, and the owner session from section I is the one used.
    #
    # The property under test is the anti-escalation cap being LIVE rather than
    # dead. It was dead for a whole wave: the mint route sat at
    # `manage_accounts`, which only an admin holds, so no operator ever reached
    # `may_grant` and the only caller who did could grant anything. So the two
    # assertions that matter here are that an OPERATOR who invites a VIEWER
    # succeeds, and the SAME operator who invites an ADMIN is refused.
    # ==================================================================
    Section "J. reference tokens are bounded, and the cap is live"

    # Authenticated requests. Section I created the `owner` account, which flipped
    # the install out of single-user mode, so from here on everything needs a
    # credential - and `Req` sends none, which is how this section first failed.
    function ReqAuth($method, $path, $bodyObj, $token) {
        $out = Join-Path $WorkDir 'respauth.json'
        $args = @('-s','-o',$out,'-w','%{http_code}','-X',$method,
                  '--connect-timeout','10','--max-time','30',
                  "http://127.0.0.1:$Port$path")
        if ($token) { $args += @('-H',"Authorization: Bearer $token") }
        if ($bodyObj) {
            $bf = Join-Path $WorkDir 'bodyauth.json'
            [System.IO.File]::WriteAllText($bf, ($bodyObj | ConvertTo-Json -Depth 12 -Compress), (New-Object System.Text.UTF8Encoding($false)))
            $args += @('-H','Content-Type: application/json','--data',"@$bf")
        }
        $code = & curl.exe @args 2>$null
        $raw = if (Test-Path $out) { [System.IO.File]::ReadAllText($out) } else { '' }
        $parsed = $null
        try { $parsed = $raw | ConvertFrom-Json -ErrorAction Stop } catch { $parsed = $null }
        return @{ code = [int]$code; raw = $raw; json = $parsed }
    }

    # An operator to invite as.
    $opCreate = ReqAuth 'POST' '/api/accounts' @{ username = 'gate-operator'; password = 'operator-pass-1'; role = 'operator' } $tok
    if ($opCreate.code -eq 200) { Ok "an operator account exists" } else { Bad "create operator" "code $($opCreate.code) $($opCreate.raw)" }
    $opLogin = Req 'POST' '/api/auth/login' @{ username = 'gate-operator'; password = 'operator-pass-1' }
    $opTok = "$($opLogin.json.token)"
    if ($opTok.Length -gt 0) { Ok "the operator can sign in" } else { Bad "operator sign-in" "code $($opLogin.code) $($opLogin.raw)" }

    # 1. An OPERATOR inviting a VIEWER succeeds. If this is refused, the cap is
    #    dead again and the whole feature is theatre.
    $opMint = ReqAuth 'POST' '/api/auth/reference-tokens' @{ name = 'gate reviewer'; grants_role = 'viewer'; server_scope = @('s1'); uses_total = 1 } $opTok
    if ($opMint.code -eq 200 -and $opMint.json.invitation.grants_role -eq 'viewer') {
        Ok "an operator may invite a viewer - the cap is alive"
    } else { Bad "operator invites viewer" "code $($opMint.code) $($opMint.raw)" }
    $invite = "$($opMint.json.token)"

    # 2. The SAME operator inviting an ADMIN is refused, naming the cap.
    $opAdmin = ReqAuth 'POST' '/api/auth/reference-tokens' @{ name = 'gate escalation'; grants_role = 'admin'; server_scope = @('s1'); uses_total = 1 } $opTok
    if ($opAdmin.code -eq 403 -and "$($opAdmin.json.error)" -like '*cannot issue an invitation granting that role*') {
        Ok "the same operator may not invite an admin, and says which cap"
    } else { Bad "operator invites admin" "code $($opAdmin.code) $($opAdmin.raw)" }

    # 3. The invitation carries the scope it was minted with.
    #    The NARROWING rule itself (a scoped issuer asking for wider) is not
    #    assertable here: `POST /api/accounts` takes no server_scope, so every
    #    account the gate can create reaches every server, and an unscoped issuer
    #    may legitimately invite covering anything. Creating a genuinely scoped
    #    issuer needs `create_scoped_account`, which has no HTTP route. That rule
    #    is therefore covered in the unit tests and deliberately not here.
    $opScoped = ReqAuth 'POST' '/api/auth/reference-tokens' @{ name = 'gate scoped'; grants_role = 'viewer'; server_scope = @('s1'); uses_total = 1 } $opTok
    $opWide = ReqAuth 'POST' '/api/auth/reference-tokens' @{ name = 'gate wide'; grants_role = 'viewer'; server_scope = @('s1','s2'); uses_total = 1 } $opTok
    # Joined, not `-eq @('s1')`: comparing a JSON array to a PowerShell array with
    # -eq does element-wise comparison and returns an ARRAY, which is not the
    # boolean this branch needs - that was the first failure here, with the API
    # itself behaving correctly.
    # Parenthesise the ARRAY, then join. `"$($array)"` stringifies first (space-joined
    # by $OFS), so joining AFTER the interpolation joins a single string and the
    # separator never lands - which is the second way this assertion failed.
    $scopedBack = ($opScoped.json.invitation.server_scope) -join ','
    $wideBack = ($opWide.json.invitation.server_scope) -join ','
    if ($scopedBack -eq 's1' -and $wideBack -eq 's1,s2') {
        Ok "an invitation carries exactly the scope it was minted with"
    } else { Bad "invitation scope round-trip" "scoped='$scopedBack' wide='$wideBack'" }

    # 4. Redeem it: an account carrying the invited role and scope.
    $redeem = Req 'POST' '/api/auth/reference' @{ token = $invite }
    if ($redeem.code -eq 200 -and $redeem.json.account.role -eq 'viewer') {
        Ok "the invitation redeems into a viewer account"
    } else { Bad "redeem invitation" "code $($redeem.code) $($redeem.raw)" }

    # 5. Redeemed AGAIN: refused, with the one opaque message.
    $again = Req 'POST' '/api/auth/reference' @{ token = $invite }
    if ($again.code -eq 401 -and "$($again.json.error)" -eq 'That invitation is not usable.') {
        Ok "a spent invitation is refused with the one message"
    } else { Bad "spend limit" "code $($again.code) $($again.raw)" }

    # 6. A token that never existed gets the SAME message - no oracle.
    $nope = Req 'POST' '/api/auth/reference' @{ token = 'AAAA-BBBB-CCCC-DDDD' }
    if ($nope.code -eq 401 -and "$($nope.json.error)" -eq "$($again.json.error)") {
        Ok "an unknown invitation is indistinguishable from a spent one"
    } else { Bad "opaque refusal" "code $($nope.code) $($nope.raw)" }

    # 7. The list carries no digest anywhere in the raw body.
    $out3 = Join-Path $WorkDir 'invitations.json'
    $null = & curl.exe -s -o $out3 -H "Authorization: Bearer $tok" "http://127.0.0.1:$Port/api/auth/reference-tokens"
    $body = [System.IO.File]::ReadAllText($out3)
    if ($body -notmatch 'token_digest') { Ok "the invitation list leaks no digest" } else { Bad "digest leak" "token_digest appears in the response" }

    # 8. Revoking kills a live invitation. An EMPTY scope here is legal because
    #    the issuer is the owner, who reaches every server.
    $live = ReqAuth 'POST' '/api/auth/reference-tokens' @{ name = 'gate revocable'; grants_role = 'viewer'; server_scope = @(); uses_total = 3 } $tok
    $liveTok = "$($live.json.token)"
    $liveId = "$($live.json.invitation.id)"
    $rev = ReqAuth 'POST' "/api/auth/reference-tokens/$liveId/revoke" @{} $tok
    if ($rev.code -eq 200) { Ok "an invitation can be revoked" } else { Bad "revoke" "code $($rev.code) $($rev.raw)" }
    $afterRevoke = Req 'POST' '/api/auth/reference' @{ token = $liveTok }
    if ($afterRevoke.code -eq 401) { Ok "a revoked invitation is dead" } else { Bad "revoked still works" "code $($afterRevoke.code) $($afterRevoke.raw)" }

    # 9. A scoped API KEY may not mint a standing invitation - the privilege
    #    confusion where the middleware saw a read-only key and the handler saw
    #    an anonymous viewer.
    $keyMint = ReqAuth 'POST' '/api/auth/keys' @{ name = 'gate-key'; capabilities = @('view'); expires_in_secs = 3600 } $opTok
    $key = "$($keyMint.json.key)"
    $viaKey = ReqAuth 'POST' '/api/auth/reference-tokens' @{ name = 'via key'; grants_role = 'viewer'; server_scope = @('s1'); uses_total = 1 } $key
    if ($viaKey.code -eq 403) { Ok "a scoped API key cannot mint a standing invitation" } else { Bad "key minting" "code $($viaKey.code) $($viaKey.raw)" }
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

   ROUND 13 - the two new features, which Part B can only reach over HTTP:

   6. In the Files inspector, open a tracked file in a git checkout. The toolbar
      must show "Copy link", "GitHub" and "Copy repo link". Click "Copy link" and
      confirm the clipboard holds a github.com .../blob/<branch>/<path> URL, and
      that the button shows its "copied" state. Open a file in a workspace that
      is NOT a git checkout and confirm all three buttons are GONE (that is the
      contract the 404 above encodes).
   7. Make the agent produce an image (a chart via bash, or a browser_ui
      screenshot) and ask for it to be sent. The image must render INLINE in
      the conversation, with its title and caption, be clickable to full size,
      and still be there after you reload the page and reopen the session.
   8. Approve the send_image prompt by hand and confirm the card names the file
      and the caption, not just "Execute tool send_image".
   9. Only when 1-8 pass, run: gh release create ...

"@ -ForegroundColor Yellow
if ($failed) { exit 1 }
exit 0