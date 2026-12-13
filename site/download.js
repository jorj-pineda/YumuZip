// Only label desktop builds. iPadOS can report itself as a touch-capable Mac.
const ua = navigator.userAgent;
const platform = navigator.userAgentData?.platform || ua;
const mobile = navigator.userAgentData?.mobile || /Android|iPhone|iPad|iPod|Mobile|CrOS/i.test(ua);
const label = document.getElementById("platform");

if (!mobile) {
  if (/Windows/i.test(platform)) label.textContent = "Windows";
  else if (/Mac/i.test(platform) && navigator.maxTouchPoints <= 1) label.textContent = "macOS";
  else if (/Linux/i.test(platform)) label.textContent = "Linux";
}
