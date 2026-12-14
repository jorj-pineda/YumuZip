// Only customize for desktop builds. iPadOS can report itself as a touch-capable Mac.
const VERSION = "0.1.0";
const RELEASE_BASE = `https://github.com/jorj-pineda/YumuZip/releases/download/v${VERSION}`;

const ua = navigator.userAgent;
const platform = navigator.userAgentData?.platform || ua;
const mobile = navigator.userAgentData?.mobile || /Android|iPhone|iPad|iPod|Mobile|CrOS/i.test(ua);

function showPlatform(name, icon, asset) {
  const link = document.getElementById("download");
  const label = document.getElementById("platform");
  if (!link || !label) return;
  link.href = `${RELEASE_BASE}/${asset}`;
  label.textContent = `Download for ${name}`;
  const logo = new Image(20, 20);
  logo.alt = "";
  logo.src = `platforms/${icon}.svg`;
  label.before(logo);
}

if (!mobile) {
  if (/Windows/i.test(platform)) {
    showPlatform("Windows", "windows11", `YumuZip-${VERSION}-windows-x86_64.zip`);
  } else if (/Mac/i.test(platform) && navigator.maxTouchPoints <= 1) {
    showPlatform("Mac", "apple", `YumuZip-${VERSION}-macos-universal.dmg`);
  } else if (/Linux/i.test(platform)) {
    showPlatform("Linux", "linux", `YumuZip-${VERSION}-linux-x86_64.tar.gz`);
  }
}
