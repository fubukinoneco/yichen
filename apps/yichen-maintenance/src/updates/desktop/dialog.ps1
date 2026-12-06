$ErrorActionPreference = 'Stop'
Microsoft.PowerShell.Utility\Add-Type -AssemblyName System.Windows.Forms
Microsoft.PowerShell.Utility\Add-Type -AssemblyName System.Drawing
[Windows.Forms.Application]::EnableVisualStyles()

$form = [Windows.Forms.Form]::new()
$form.Text = 'YiChen'
$form.StartPosition = 'CenterScreen'
$form.ClientSize = [Drawing.Size]::new(620, 350)
$form.MinimumSize = [Drawing.Size]::new(460, 285)
$form.AutoScaleMode = 'Dpi'
$form.Font = [Drawing.SystemFonts]::MessageBoxFont
$form.BackColor = [Drawing.SystemColors]::Window
$form.MaximizeBox = $false

$layout = [Windows.Forms.TableLayoutPanel]::new()
$layout.Dock = 'Fill'
$layout.Padding = [Windows.Forms.Padding]::new(22)
$layout.ColumnCount = 1
$layout.RowCount = 4
[void]$layout.ColumnStyles.Add([Windows.Forms.ColumnStyle]::new('Percent', 100))
[void]$layout.RowStyles.Add([Windows.Forms.RowStyle]::new('Absolute', 36))
[void]$layout.RowStyles.Add([Windows.Forms.RowStyle]::new('Absolute', 22))
[void]$layout.RowStyles.Add([Windows.Forms.RowStyle]::new('Percent', 100))
[void]$layout.RowStyles.Add([Windows.Forms.RowStyle]::new('Absolute', 44))

$heading = [Windows.Forms.Label]::new()
$heading.Dock = 'Fill'
$heading.Text = 'YiChen'
$heading.Font = [Drawing.Font]::new($form.Font.FontFamily, 14, [Drawing.FontStyle]::Bold)
$layout.Controls.Add($heading, 0, 0)
$progress = [Windows.Forms.ProgressBar]::new()
$progress.Dock = 'Fill'
$progress.Style = 'Marquee'
$progress.MarqueeAnimationSpeed = 30
$layout.Controls.Add($progress, 0, 1)
$detail = [Windows.Forms.TextBox]::new()
$detail.Dock = 'Fill'
$detail.Multiline = $true
$detail.ReadOnly = $true
$detail.BorderStyle = 'None'
$detail.BackColor = [Drawing.SystemColors]::Window
$detail.ScrollBars = 'Vertical'
$detail.Margin = [Windows.Forms.Padding]::new(3, 10, 3, 0)
$layout.Controls.Add($detail, 0, 2)

$buttons = [Windows.Forms.FlowLayoutPanel]::new()
$buttons.Dock = 'Fill'
$buttons.FlowDirection = 'RightToLeft'
$buttons.WrapContents = $false
$primary = [Windows.Forms.Button]::new()
$cancel = [Windows.Forms.Button]::new()
foreach ($button in @($primary, $cancel)) {
    $button.AutoSize = $true
    $button.MinimumSize = [Drawing.Size]::new(106, 30)
    $button.Visible = $false
    $buttons.Controls.Add($button)
}
$layout.Controls.Add($buttons, 0, 3)
$form.Controls.Add($layout)

$script:mode = 'busy'
$script:action = ''
$script:stages = [Collections.Generic.Queue[string]]::new()
$script:lastStage = ''
function Send-Choice([string]$choice) {
    $script:mode = 'busy'
    $primary.Visible = $false
    $cancel.Visible = $false
    $progress.Visible = $true
    [Console]::Out.WriteLine($choice)
    [Console]::Out.Flush()
}
$primary.Add_Click({
    if ($script:mode -eq 'confirm' -or $script:mode -eq 'restart') { Send-Choice $script:action }
    elseif ($script:mode -eq 'dismiss') { $form.Close() }
})
$cancel.Add_Click({ if ($script:mode -eq 'confirm') { Send-Choice 'cancel' } })
$form.Add_FormClosing({
    param($sender, $eventArgs)
    if ($eventArgs.CloseReason -eq 'UserClosing' -and $script:mode -in @('busy', 'confirm')) {
        $eventArgs.Cancel = $true
        if ($script:mode -eq 'confirm') {
            # Closing abandons the whole optional phase, not just the current model.
            $choice = if ($script:action -in @('check_models', 'select_model', 'restore_models')) { 'cancel_models' } else { 'cancel' }
            Send-Choice $choice
        }
    }
})
$form.Add_Shown({ Send-Choice 'ready' })

# Use the asynchronous StreamReader, not Console.In's synchronized reader.
$inputReader = [IO.StreamReader]::new([Console]::OpenStandardInput(), [Text.Encoding]::UTF8)
$script:pendingRead = $inputReader.ReadLineAsync()
$timer = [Windows.Forms.Timer]::new()
$timer.Interval = 75
$timer.Add_Tick({
    try {
        for ($i = 0; $i -lt 16 -and $script:pendingRead.IsCompleted; $i++) {
            $line = $script:pendingRead.GetAwaiter().GetResult()
            if ($null -eq $line) { $script:mode = 'exit'; $form.Close(); return }
            $script:pendingRead = $inputReader.ReadLineAsync()
            $message = Microsoft.PowerShell.Utility\ConvertFrom-Json -InputObject $line
            if ($message.kind -eq 'progress' -and $script:mode -ne 'busy') { continue }
            $heading.Text = [string]$message.title
            if ($message.kind -eq 'progress') {
                if ($script:lastStage -ne [string]$message.title) {
                    $script:lastStage = [string]$message.title
                    $script:stages.Enqueue(('{0:HH:mm:ss}  {1}' -f [DateTime]::Now, $script:lastStage))
                    if ($script:stages.Count -gt 48) { [void]$script:stages.Dequeue() }
                }
                $detail.Text = ([string]$message.detail) + "`r`n`r`n" + ($script:stages.ToArray() -join "`r`n")
                $detail.Select($detail.TextLength, 0)
                $detail.ScrollToCaret()
                continue
            }
            $detail.Text = [string]$message.detail
            $detail.Select(0, 0)
            if ($message.kind -eq 'confirm') {
                $script:mode = 'confirm'
                $script:action = [string]$message.action
                $progress.Visible = $false
                $primary.Text = [string]$message.primary
                $cancel.Text = [string]$message.cancel
                $primary.Visible = $true
                $cancel.Visible = $true
                [void]$cancel.Focus()
            } elseif ($message.kind -eq 'finished') {
                $script:mode = if ($message.restart) { 'restart' } else { 'dismiss' }
                $script:action = 'restart'
                $progress.Visible = $false
                $cancel.Visible = $false
                $primary.Text = [string]$message.primary
                $primary.Visible = $true
                [void]$detail.Focus()
            }
        }
    } catch {
        $script:mode = 'exit'
        $form.Close()
    }
})
$timer.Start()
[Windows.Forms.Application]::Run($form)
$timer.Dispose()
