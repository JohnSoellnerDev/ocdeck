use super::*;

#[test]
fn scripts_for_powershell_are_utf16_and_base64() {
    // PowerShell computes the same with [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes('dir "ä"'))
    assert_eq!(encoded("dir \"ä\""), "ZABpAHIAIAAiAOQAIgA=");
}
