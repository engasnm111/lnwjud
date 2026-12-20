# Overrides for the embedded v5 provider. An element's name is not a window title.
function Resolve-Window {
  param([object]$Parameters, [switch]$PreferCapturable, [object]$WindowIndexOverride = $null)
  $index = Get-Field $Parameters 'window_index'
  if ($null -ne $WindowIndexOverride) { $index = $WindowIndexOverride }
  $candidates = @([LnwjudNative]::Windows())
  foreach ($key in @('hwnd','window_id','process_id','pid','title','process_name','app_name','name')) {
    $selector = Get-Field $Parameters $key
    if ($null -eq $selector) { continue }
    if ([string]::IsNullOrWhiteSpace([string]$selector)) { throw 'Invalid selector' }
    $candidates = @($candidates | Where-Object {
      $candidate = $_
      switch ($key) {
        { $_ -in @('hwnd','window_id') } { [string]$candidate.hwnd -eq [string]$selector; break }
        { $_ -in @('process_id','pid') } { [string]$candidate.process_id -eq [string]$selector; break }
        'title' { ([string]$candidate.title).IndexOf([string]$selector, [StringComparison]::OrdinalIgnoreCase) -ge 0; break }
        default { $candidate.process_name -ieq $selector }
      }
    })
  }
  if ($null -ne (Get-Field $Parameters 'bundle_id')) { throw 'Unsupported selector' }
  if ($null -ne $index) {
    if ($index -isnot [int] -and $index -isnot [long]) { throw 'Invalid selector' }
    if ($index -lt 0 -or $index -ge $candidates.Count) { throw 'Window not found' }
    $candidates = @($candidates[$index])
  }
  if ($candidates.Count -gt 1) { throw 'Ambiguous target' }
  if ($candidates.Count -eq 0) { throw 'Window not found' }
  $selected = $candidates[0]
  if ($PreferCapturable -and ($selected.minimized -or -not $selected.visible)) { throw 'Window is not visible' }
  return $selected
}

function Get-UiRoot {
  param([object]$Parameters)
  $selector = $Parameters | Select-Object hwnd,window_id,window_index,pid,process_id,title,process_name,app_name,bundle_id
  foreach ($field in $selector.PSObject.Properties) {
    if ($null -ne $field.Value) {
      $window = Resolve-Window $selector
      return [System.Windows.Automation.AutomationElement]::FromHandle([IntPtr]([int64]$window.hwnd))
    }
  }
  return [System.Windows.Automation.AutomationElement]::RootElement
}

function Find-UiElement {
  param([object]$Root, [object]$Parameters)
  $conditions = @()
  $name = Get-Field $Parameters 'name'
  $automationId = Get-Field $Parameters 'automation_id'
  if ($name -is [string] -and $name.Length -gt 0) {
    $conditions += [System.Windows.Automation.PropertyCondition]::new([System.Windows.Automation.AutomationElement]::NameProperty, $name)
  }
  if ($automationId -is [string] -and $automationId.Length -gt 0) {
    $conditions += [System.Windows.Automation.PropertyCondition]::new([System.Windows.Automation.AutomationElement]::AutomationIdProperty, $automationId)
  }
  if (!$conditions.Count) { throw 'Invalid selector' }
  $condition = $conditions[0]
  if ($conditions.Count -gt 1) {
    $condition = [System.Windows.Automation.AndCondition]::new($conditions[0], $conditions[1])
  }
  $matches = $Root.FindAll([System.Windows.Automation.TreeScope]::Descendants, $condition)
  if ($matches.Count -gt 1) { throw 'Ambiguous target' }
  if ($matches.Count -eq 0) { throw 'UI element was not found' }
  return $matches[0]
}

function Import-Ocr {
  Add-Type -AssemblyName System.Runtime.WindowsRuntime
  [void][Windows.Media.Ocr.OcrEngine,Windows.Foundation,ContentType=WindowsRuntime]
  [void][Windows.Graphics.Imaging.BitmapDecoder,Windows.Graphics.Imaging,ContentType=WindowsRuntime]
  [void][Windows.Graphics.Imaging.SoftwareBitmap,Windows.Graphics.Imaging,ContentType=WindowsRuntime]
  [void][Windows.Media.Ocr.OcrResult,Windows.Foundation,ContentType=WindowsRuntime]
}

function Wait-WinRT {
  param([object]$Operation, [Type]$ResultType)
  $asTask = [System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object {
    $_.Name -eq 'AsTask' -and $_.IsGenericMethod -and $_.GetParameters().Count -eq 1 -and
    $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation' + [char]96 + '1'
  } | Select-Object -First 1
  $task = $asTask.MakeGenericMethod($ResultType).Invoke($null, @($Operation))
  return $task.GetAwaiter().GetResult()
}

function Ensure-NativeBridge {
  if (-not ('LnwjudNative' -as [type])) {
    Add-Type -TypeDefinition $nativeSource -ErrorAction Stop | Out-Null
  }
  $script:physicalPixelCoordinates = [LnwjudNative]::EnsurePhysicalPixelCoordinates()
}

function Get-ForegroundWindowHandle {
  if ('LnwjudNative' -as [type]) {
    return [LnwjudNative]::GetForegroundWindow()
  }
  if (-not ('LnwjudUser32' -as [type])) {
    $dyn = [AppDomain]::CurrentDomain.DefineDynamicAssembly(
      [Reflection.AssemblyName]::new('LnwjudUser32'),
      [Reflection.Emit.AssemblyBuilderAccess]::Run
    )
    $mod = $dyn.DefineDynamicModule('LnwjudUser32')
    $tb = $mod.DefineType('LnwjudUser32', 'Public,Abstract,Sealed')
    [void]$tb.DefinePInvokeMethod(
      'GetForegroundWindow',
      'user32.dll',
      'Public,Static,PinvokeImpl',
      'Standard',
      [IntPtr],
      @(),
      'Winapi',
      'Unicode'
    )
    [void]$tb.CreateType()
  }
  return [LnwjudUser32]::GetForegroundWindow()
}

function Invoke-Ocr {
  param([object]$Payload)
  try { Import-Ocr } catch { throw 'OCR unavailable' }
  if ($null -ne $Payload.language) {
    $language = [Windows.Media.Ocr.OcrEngine]::AvailableRecognizerLanguages | Where-Object {
      $_.LanguageTag -ieq $Payload.language
    } | Select-Object -First 1
    if ($null -eq $language) { throw 'OCR language unavailable' }
    $engine = [Windows.Media.Ocr.OcrEngine]::TryCreateFromLanguage($language)
  } else {
    $engine = [Windows.Media.Ocr.OcrEngine]::TryCreateFromUserProfileLanguages()
  }
  if ($null -eq $engine) { throw 'OCR language unavailable' }
  $encoded = $Payload.image_base64
  if ($null -eq $encoded) {
    Ensure-NativeBridge
    $source = if ($null -ne $Payload.app -or $null -ne $Payload.window_index) { 'capture_window' }
      elseif ($null -ne $Payload.region) { 'capture_region' }
      else { 'capture_display' }
    $encoded = (Invoke-VisionAction $source $Payload).data_base64
  }
  try {
    $bytes = [Convert]::FromBase64String($encoded)
    if (!$bytes.Length -or $bytes.Length -gt 8MB) { throw 'Invalid image' }
    $stream = [IO.MemoryStream]::new($bytes, $false)
    $random = [System.IO.WindowsRuntimeStreamExtensions]::AsRandomAccessStream($stream)
    $decoder = Wait-WinRT ([Windows.Graphics.Imaging.BitmapDecoder]::CreateAsync($random)) ([Windows.Graphics.Imaging.BitmapDecoder])
    $limit = [Windows.Media.Ocr.OcrEngine]::MaxImageDimension
    if ($decoder.PixelWidth -gt $limit -or $decoder.PixelHeight -gt $limit -or [long]$decoder.PixelWidth * $decoder.PixelHeight -gt 32000000) {
      throw 'Invalid image'
    }
    $bitmap = Wait-WinRT ($decoder.GetSoftwareBitmapAsync()) ([Windows.Graphics.Imaging.SoftwareBitmap])
  } catch {
    throw 'Invalid image'
  } finally {
    if ($null -ne $random) { $random.Dispose() }
    if ($null -ne $stream) { $stream.Dispose() }
  }
  try {
    $text = Wait-WinRT ($engine.RecognizeAsync($bitmap)) ([Windows.Media.Ocr.OcrResult])
    return [ordered]@{
      available = $true; ready = $true; backend = 'Windows.Media.Ocr'
      language = $engine.RecognizerLanguage.LanguageTag; text = $text.Text
      lines = @($text.Lines | ForEach-Object { $_.Text })
    }
  } finally {
    $bitmap.Dispose()
  }
}

$request = $desktopFrame | ConvertFrom-Json
$payload = $request.input
try {
  $value = switch ($request.operation) {
    'notification' { Invoke-NotificationAction $payload.action $payload }
    'file_dialog' { Invoke-FileDialogAction $payload.action $payload }
    'clipboard' {
      if ($payload.action -notin @('get_text','set_text')) { throw 'Invalid selector' }
      $clip = Invoke-ClipboardAction $payload.action $payload
      if ($payload.action -eq 'get_text' -and $clip.text.Length -gt 65536) { throw 'Clipboard too large' }
      $clip
    }
    'audio' {
      if ($payload.action -ne 'play') { throw 'Invalid selector' }
      $samples = [Convert]::FromBase64String($payload.wave_base64)
      if ($samples.Length -gt 8MB) { throw 'Invalid selector' }
      $stream = [IO.MemoryStream]::new($samples,$false)
      try {
        $player = [System.Media.SoundPlayer]::new($stream)
        try { $player.Load(); $player.PlaySync() } finally { $player.Dispose() }
      } finally { $stream.Dispose() }
      [ordered]@{played = $true}
    }
    'window' {
      Ensure-NativeBridge
      Invoke-WindowAction $payload.operation $payload
    }
    'accessibility' {
      if ($payload.action -ne 'status') { Ensure-NativeBridge }
      Invoke-AccessibilityAction $payload.action $payload
    }
    'input_event' {
      if ($payload.operation -eq 'status') {
        [ordered]@{available = $true; ready = [Environment]::UserInteractive; backend = 'Win32 SendInput'}
      } else {
        if ($null -ne $payload.expected_window_id -and [string](Get-ForegroundWindowHandle).ToInt64() -cne $payload.expected_window_id) {
          throw 'Focus changed'
        }
        Ensure-NativeBridge
        Invoke-InputAction $payload.operation $payload
      }
    }
    'vision' {
      if ($payload.action -eq 'status') {
        Add-Type -AssemblyName System.Drawing
        Add-Type -AssemblyName System.Windows.Forms
        $languages = @()
        try {
          Import-Ocr
          $languages = @([Windows.Media.Ocr.OcrEngine]::AvailableRecognizerLanguages | ForEach-Object { $_.LanguageTag })
        } catch { }
        [ordered]@{available = $true; ready = [Environment]::UserInteractive; backend = 'Win32/System.Drawing'; ocr_languages = $languages}
      } elseif ($payload.action -eq 'ocr') {
        Invoke-Ocr $payload
      } else {
        Ensure-NativeBridge
        Invoke-VisionAction $payload.action $payload
      }
    }
    default { throw 'Unsupported selector' }
  }
  $result = Success $value
} catch {
  $code = switch ($_.Exception.Message) {
    'Focus changed' { 'CONFLICT' }
    'Ambiguous target' { 'CONFLICT' }
    'Window not found' { 'FILE_NOT_FOUND' }
    'UI element was not found' { 'FILE_NOT_FOUND' }
    'Invalid selector' { 'INVALID_INPUT' }
    'Unsupported selector' { 'UNSUPPORTED_PLATFORM' }
    'Window is not visible' { 'CONFLICT' }
    'OCR unavailable' { 'UNSUPPORTED_PLATFORM' }
    'OCR language unavailable' { 'OCR_LANGUAGE_UNAVAILABLE' }
    'Invalid image' { 'INVALID_INPUT' }
    'Clipboard too large' { 'FILE_TOO_LARGE' }
    default { 'INTERNAL_ERROR' }
  }
  $result = Failure $code 'Desktop provider failed'
}
$result.id = $request.id
[Console]::WriteLine(($result | ConvertTo-Json -Compress -Depth 50))
