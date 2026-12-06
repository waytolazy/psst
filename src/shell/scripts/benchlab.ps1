# BenchLab shell integration for PowerShell (Windows PowerShell 5.1 and PowerShell 7+).
#
# BenchLab starts PowerShell with `-NoExit -Command <this script>`, after the
# user's profile has run. The script is passed inline, as one line, so the
# execution policy never blocks it; for that reason it must not contain
# double quotes, block comments or trailing comments, each statement must end
# on its own line, and `else` must follow its closing brace on the same line.
#
# It wraps the current `prompt` function (whatever the profile, starship or
# oh-my-posh defined) to report the working directory (OSC 7) and to mark
# prompts and commands (OSC 133 A/B/C/D). `$?` and `$LASTEXITCODE` reach the
# wrapped prompt, and the next command line, unchanged.

if (-not (Get-Variable -Name __benchlab -Scope Global -ErrorAction Ignore)) {
    $global:__benchlab = @{
        Installed = $false
        Prompt = $function:prompt
        ReadLine = $null
        HistoryId = -1
        Running = $false
        Usable = $false
        Init = $env:BENCHLAB_INIT_COMMAND
    }
    $env:BENCHLAB_INIT_COMMAND = $null
}

$global:__benchlab.Usable = $Host.Name -eq 'ConsoleHost' -and $Host.UI.SupportsVirtualTerminal
if ($ExecutionContext.SessionState.LanguageMode -ne 'FullLanguage') {
    $global:__benchlab.Usable = $false
}

if ($global:__benchlab.Usable -and -not $global:__benchlab.Installed) {
    $global:__benchlab.Installed = $true

    function global:prompt {
        $ok = $global:?
        Set-StrictMode -Off
        $exit = $global:LASTEXITCODE
        $state = $global:__benchlab
        $esc = [string][char]27
        $bel = [string][char]7
        $out = ''

        # 133;D for the command line that just finished, if there was one.
        $last = Get-History -Count 1
        $id = 0
        if ($last) {
            $id = $last.Id
        }
        if ($state.Running -or ($state.HistoryId -ge 0 -and $id -ne $state.HistoryId)) {
            $code = 0
            if (-not $ok) {
                $code = 1
                if ($exit -is [int] -and $exit -ne 0) {
                    $code = $exit
                }
            }
            $out += $esc + ']133;D;' + $code + $bel
        }
        $state.Running = $false
        $state.HistoryId = $id

        # OSC 7 with the location as a file:// URL (file system locations only).
        $location = $ExecutionContext.SessionState.Path.CurrentLocation
        if ($location.Provider.Name -eq 'FileSystem') {
            $path = $location.ProviderPath.Replace('\', '/')
            if (-not $path.StartsWith('/')) {
                $path = '/' + $path
            }
            $path = ($path.Split('/') | ForEach-Object { [uri]::EscapeDataString($_) }) -join '/'
            $out += $esc + ']7;file://' + [Environment]::MachineName + $path + $bel
        }

        $out += $esc + ']133;A' + $bel
        $Host.UI.Write($out)

        # PSReadLine (loaded after this script runs) reads the command line.
        # Wrap it once it exists: 133;B goes out when it starts reading, which
        # is right after the prompt was drawn, and 133;C when a line is accepted.
        if (-not $state.ReadLine -and (Test-Path Function:\PSConsoleHostReadLine)) {
            $state.ReadLine = $function:PSConsoleHostReadLine
            function global:PSConsoleHostReadLine {
                $Host.UI.Write([string][char]27 + ']133;B' + [string][char]7)
                $line = & $global:__benchlab.ReadLine
                if ($line -match '\S') {
                    $global:__benchlab.Running = $true
                    $Host.UI.Write([string][char]27 + ']133;C' + [string][char]7)
                }
                $line
            }
        }

        # Run the wrapped prompt with the automatic variables as the command left them.
        $global:LASTEXITCODE = $exit
        if (-not $ok) {
            Write-Error '' -ErrorAction Ignore
        }
        $text = @(& $state.Prompt)
        $global:LASTEXITCODE = $exit
        if ($text.Count -gt 0) {
            $text = [string]$text[0]
        } else {
            $text = 'PS> '
        }
        if ($state.ReadLine) {
            $text
        } else {
            $text + $esc + ']133;B' + $bel
        }

        # This must stay last: it leaves `$?` false for the next command line.
        if (-not $ok) {
            Write-Error '' -ErrorAction Ignore
        }
    }
}

# A BenchLab privacy tab keeps no PSReadLine history file.
if ($env:BENCHLAB_PRIVATE) {
    if (Get-Command Set-PSReadLineOption -ErrorAction Ignore) {
        Set-PSReadLineOption -HistorySaveStyle SaveNothing
    }
}

# BenchLab passes a command to run at startup (e.g. a task) in BENCHLAB_INIT_COMMAND.
if ($global:__benchlab.Init) {
    if ($global:__benchlab.Installed) {
        $global:__benchlab.Running = $true
        $Host.UI.Write([string][char]27 + ']133;C' + [string][char]7)
    }
    $global:__benchlab.Command = $global:__benchlab.Init
    $global:__benchlab.Init = $null
    Invoke-Expression $global:__benchlab.Command
}
