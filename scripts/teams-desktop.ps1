# Drives the installed Microsoft Teams desktop client through UI Automation for the desktop guest test.
# windows                     prints "<handle>|<title>" of every titled Teams window
# click <handle> <regex>      clicks the first control whose name matches, prints its name
# names <handle> <regex>      prints the names of the controls that match
# name-field <handle> <text>  fills the guest name field without key presses, prints what it holds
# open <uri>                  opens a link with its registered program
param([string]$Action, [string]$Target, [string]$Text)
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$everything = [Windows.Automation.Condition]::TrueCondition
if ($Action -eq 'open') { Start-Process $Target; exit 0 }
if ($Action -eq 'windows') {
  $processIds = (Get-Process ms-teams -ErrorAction SilentlyContinue).Id
  foreach ($window in [Windows.Automation.AutomationElement]::RootElement.FindAll('Children', $everything)) {
    if ($processIds -contains $window.Current.ProcessId -and $window.Current.Name) { "$($window.Current.NativeWindowHandle)|$($window.Current.Name)" }
  }
  exit 0
}
$window = [Windows.Automation.AutomationElement]::FromHandle([IntPtr][long]$Target)
if ($Action -eq 'name-field') {
  $isEdit = New-Object Windows.Automation.PropertyCondition([Windows.Automation.AutomationElement]::ControlTypeProperty, [Windows.Automation.ControlType]::Edit)
  $field = $window.FindFirst('Descendants', $isEdit)
  if (-not $field) { exit 1 }
  $field.GetCurrentPattern([Windows.Automation.ValuePattern]::Pattern).SetValue($Text); Start-Sleep 1
  $field.GetCurrentPattern([Windows.Automation.ValuePattern]::Pattern).Current.Value
  exit 0
}
foreach ($element in $window.FindAll('Descendants', $everything)) {
  if (-not $element.Current.Name -or $element.Current.Name -notmatch $Text) { continue }
  if ($Action -eq 'names') { $element.Current.Name; continue }
  $pattern = $null
  if ($element.TryGetCurrentPattern([Windows.Automation.TogglePattern]::Pattern, [ref]$pattern)) { $pattern.Toggle() }
  elseif ($element.TryGetCurrentPattern([Windows.Automation.InvokePattern]::Pattern, [ref]$pattern)) { $pattern.Invoke() }
  else { continue }
  $element.Current.Name
  exit 0
}
if ($Action -eq 'click') { exit 1 }
