use std::time::Duration;
async fn try_it(kill: bool) {
    let mut cmd = tokio::process::Command::new("sleep");
    cmd.arg("30").kill_on_drop(kill);
    let child = cmd.spawn().unwrap();
    let pid = child.id().unwrap();
    let r = tokio::time::timeout(Duration::from_secs(1), child.wait_with_output()).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let alive = std::process::Command::new("kill").args(["-0", &pid.to_string()]).status().unwrap().success();
    println!("kill_on_drop({kill}): timed out = {}, child {pid} still running afterwards = {alive}", r.is_err());
    if alive { let _ = std::process::Command::new("kill").arg(pid.to_string()).status(); }
}
#[tokio::main]
async fn main() { try_it(false).await; try_it(true).await; }
