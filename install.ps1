# Installs or updates Pokey on Windows (PowerShell):
#
#   irm https://raw.githubusercontent.com/randomdevtom/pokey/main/install.ps1 | iex
#
# Puts pokey.exe in %LOCALAPPDATA%\Programs\Pokey, adds it to your PATH and
# to the Start menu. Nothing needs administrator rights.
#
# A test version: $env:POKEY_VERSION = 'v0.10.0-test.1'; then the line above.

& {
    $ErrorActionPreference = 'Stop'
    $ProgressPreference = 'SilentlyContinue'

    $repo = 'randomdevtom/pokey'
    $asset = 'pokey-windows-x86_64.exe'
    # $env:POKEY_VERSION = 'v0.10.0-test.1' installs that release (a test
    # version) instead of the latest.
    if ($env:POKEY_VERSION) {
        $url = "https://github.com/$repo/releases/download/$($env:POKEY_VERSION)/$asset"
    }
    else {
        $url = "https://github.com/$repo/releases/latest/download/$asset"
    }
    $dir = Join-Path $env:LOCALAPPDATA 'Programs\Pokey'
    $exe = Join-Path $dir 'pokey.exe'

    if (-not [Environment]::Is64BitOperatingSystem) {
        throw 'Pokey needs 64-bit Windows.'
    }

    $tmp = Join-Path ([IO.Path]::GetTempPath()) ('pokey-' + [guid]::NewGuid())
    New-Item -ItemType Directory -Force -Path $tmp | Out-Null
    try {
        Write-Host "Downloading $asset..."
        try {
            Invoke-WebRequest -UseBasicParsing -Uri $url -OutFile "$tmp\pokey.exe"
        }
        catch {
            throw "Could not download $url (no internet, or no Pokey release published yet: see https://github.com/$repo/releases). $($_.Exception.Message)"
        }
        Invoke-WebRequest -UseBasicParsing -Uri "$url.sha256" -OutFile "$tmp\pokey.sha256"
        $expected = ((Get-Content "$tmp\pokey.sha256" -Raw).Trim() -split '\s+')[0].ToLower()
        $actual = (Get-FileHash "$tmp\pokey.exe" -Algorithm SHA256).Hash.ToLower()
        if ($expected -ne $actual) {
            throw 'Checksum mismatch, not installing.'
        }

        $running = Get-Process -Name pokey -ErrorAction SilentlyContinue
        if ($running) {
            Write-Host 'Stopping the running Pokey to update it...'
            $running | Stop-Process -Force
            Start-Sleep -Milliseconds 500
        }

        New-Item -ItemType Directory -Force -Path $dir | Out-Null
        Move-Item -Force -Path "$tmp\pokey.exe" -Destination $exe
    }
    finally {
        Remove-Item -Recurse -Force -Path $tmp -ErrorAction SilentlyContinue
    }

    $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
    if (-not $userPath) { $userPath = '' }
    if (-not (($userPath -split ';') -contains $dir)) {
        $newPath = (($userPath.TrimEnd(';'), $dir) | Where-Object { $_ }) -join ';'
        [Environment]::SetEnvironmentVariable('Path', $newPath, 'User')
        $env:Path = "$env:Path;$dir"
    }

    $shortcut = Join-Path ([Environment]::GetFolderPath('Programs')) 'Pokey.lnk'
    $shell = New-Object -ComObject WScript.Shell
    $link = $shell.CreateShortcut($shortcut)
    $link.TargetPath = $exe
    $link.WorkingDirectory = $dir
    $link.Description = 'Two friends, two computers, one shared desktop'
    $link.Save()

    Write-Host "Installed Pokey to $exe"
    if ($running) {
        Start-Process -FilePath $exe
        Write-Host 'Restarted Pokey with the new version.'
    }
    else {
        Write-Host 'Start it from the Start menu, or run: pokey'
    }
}
