// SPDX-License-Identifier: GPL-3.0-or-later
pub(super) fn task_xml(account: &str, executable: &str) -> String {
    let executable = executable
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>Apply the CMP Voltage profile at sign-in and after resume from sleep.</Description></RegistrationInfo>
  <Triggers>
    <LogonTrigger><Enabled>true</Enabled><UserId>{account}</UserId></LogonTrigger>
    <EventTrigger>
      <Enabled>true</Enabled>
      <Subscription>&lt;QueryList&gt;&lt;Query Id="0" Path="System"&gt;&lt;Select Path="System"&gt;*[System[Provider[@Name='Microsoft-Windows-Power-Troubleshooter'] and EventID=1]]&lt;/Select&gt;&lt;/Query&gt;&lt;/QueryList&gt;</Subscription>
    </EventTrigger>
  </Triggers>
  <Principals><Principal id="Startup">
    <UserId>{account}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>HighestAvailable</RunLevel>
  </Principal></Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <ExecutionTimeLimit>PT2M</ExecutionTimeLimit>
  </Settings>
  <Actions Context="Startup"><Exec>
    <Command>{executable}</Command><Arguments>--apply-startup</Arguments>
  </Exec></Actions>
</Task>
"#
    )
}

#[cfg(test)]
#[test]
fn task_runs_headless_for_the_selected_account_and_escapes_its_executable() {
    let xml = task_xml("S-1-5-21-42", "Program Files/Example & Tools/startup.exe");
    assert_eq!(xml.matches("<UserId>S-1-5-21-42</UserId>").count(), 2);
    assert!(xml.contains("<LogonType>InteractiveToken</LogonType>"));
    assert!(xml.contains("<RunLevel>HighestAvailable</RunLevel>"));
    assert!(xml.contains("<EventTrigger>"));
    assert!(xml.contains("Microsoft-Windows-Power-Troubleshooter"));
    assert!(xml.contains("<Command>Program Files/Example &amp; Tools/startup.exe</Command>"));
    assert!(xml.contains("<Arguments>--apply-startup</Arguments>"));
}
