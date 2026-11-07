$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false)
[Console]::InputEncoding = New-Object System.Text.UTF8Encoding($false)
$recognizer = $null
$synthesizer = $null
$wave = $null
function Emit($value) { [Console]::WriteLine(($value | ConvertTo-Json -Compress -Depth 4)); [Console]::Out.Flush() }
try {
    $request = [Console]::ReadLine() | ConvertFrom-Json
    Add-Type -AssemblyName System.Speech
    if ($request.action -eq 'probe') {
        $languages = @([System.Speech.Recognition.SpeechRecognitionEngine]::InstalledRecognizers() |
            ForEach-Object { $_.Culture.Name } | Sort-Object -Unique)
        Emit @{ available = ($languages.Count -gt 0); platform = 'windows'; languages = $languages;
            code = $(if ($languages.Count -gt 0) { $null } else { 'speech.wake_engine_unavailable' }) }
    } elseif ($request.action -eq 'cue') {
        $text = switch ($request.cue) { 'here' { '在的在的，你说' } 'please' { '嗯，请说' } default { throw 'speech.cue_input_invalid' } }
        $synthesizer = New-Object System.Speech.Synthesis.SpeechSynthesizer
        $voice = @($synthesizer.GetInstalledVoices() | Where-Object {
            $_.Enabled -and $_.VoiceInfo.Culture.Name -eq 'zh-CN' -and $_.VoiceInfo.Name -like 'Microsoft *'
        }) | Select-Object -First 1
        if ($null -eq $voice) { throw 'speech.cue_voice_unavailable' }
        $synthesizer.SelectVoice($voice.VoiceInfo.Name)
        $wave = New-Object System.IO.MemoryStream
        $synthesizer.SetOutputToWaveStream($wave)
        $synthesizer.Speak($text)
        $synthesizer.SetOutputToNull()
        Emit @{ wav_base64 = [Convert]::ToBase64String($wave.ToArray()); provenance = 'local_system_voice_not_redistributed' }
    } elseif ($request.action -eq 'wake') {
        if ([string]::IsNullOrWhiteSpace($request.keyword) -or $request.keyword.Length -gt 64 -or
            $request.keyword -match '[\x00-\x1f\x7f]' -or $request.language -notin @('zh-CN', 'en-US', 'ja-JP')) {
            throw 'speech.wake_word_invalid'
        }
        $engine = @([System.Speech.Recognition.SpeechRecognitionEngine]::InstalledRecognizers() |
            Where-Object { $_.Culture.Name -eq $request.language }) | Select-Object -First 1
        if ($null -eq $engine) { throw 'speech.wake_language_unavailable' }
        $recognizer = [System.Speech.Recognition.SpeechRecognitionEngine]::new($engine.Id)
        $grammar = [System.Speech.Recognition.GrammarBuilder]::new()
        $grammar.Culture = $engine.Culture
        $grammar.Append([string]$request.keyword)
        $recognizer.LoadGrammar([System.Speech.Recognition.Grammar]::new($grammar))
        $recognizer.SetInputToDefaultAudioDevice()
        Emit @{ phase = 'listening' }
        while ($true) {
            $result = $recognizer.Recognize([TimeSpan]::FromSeconds(1))
            if ($null -ne $result -and $result.Confidence -ge 0.55 -and
                [string]::Equals($result.Text, [string]$request.keyword, [StringComparison]::InvariantCultureIgnoreCase)) {
                $recognizer.SetInputToNull()
                $recognizer.Dispose()
                $recognizer = $null
                Emit @{ phase = 'woke' }
                break
            }
        }
    } else { throw 'speech.wake_request_invalid' }
} catch {
    $code = [string]$_.Exception.Message
    if ($code -notmatch '^speech\.[a-z_]+$') { $code = 'speech.wake_engine_unavailable' }
    Emit @{ phase = 'failed'; code = $code }
    exit 1
} finally {
    if ($null -ne $recognizer) { $recognizer.Dispose() }
    if ($null -ne $synthesizer) { $synthesizer.Dispose() }
    if ($null -ne $wave) { $wave.Dispose() }
}
