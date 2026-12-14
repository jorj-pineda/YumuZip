// Only customize for desktop builds. iPadOS can report itself as a touch-capable Mac.
const ua = navigator.userAgent;
const platform = navigator.userAgentData?.platform || ua;
const mobile = navigator.userAgentData?.mobile || /Android|iPhone|iPad|iPod|Mobile|CrOS/i.test(ua);

async function showPlatform(name, icon, suffix) {
  const link = document.getElementById("download");
  const label = document.getElementById("platform");
  if (!link || !label) return;
  label.textContent = `Download for ${name}`;
  const logo = new Image(20, 20);
  logo.alt = "";
  logo.src = `platforms/${icon}.svg`;
  label.before(logo);

  // Keep the HTML link to the latest release until GitHub confirms the asset.
  try {
    const response = await fetch("https://api.github.com/repos/jorj-pineda/YumuZip/releases/latest");
    if (!response.ok) return;
    const { draft, prerelease, tag_name: tag, assets } = await response.json();
    if (draft || prerelease || !/^v[0-9][0-9A-Za-z.+-]*$/.test(tag)) return;

    const filename = `YumuZip-${tag.slice(1)}-${suffix}`;
    const expected = `https://github.com/jorj-pineda/YumuZip/releases/download/${tag}/${filename}`;
    const asset = assets.find(
      item => item.state === "uploaded" && item.browser_download_url === expected
    );
    if (asset) link.href = asset.browser_download_url;
    document.getElementById("release")?.prepend(`${tag} · `);
  } catch {
    // Offline, blocked or invalid API responses leave the release page available.
  }
}

if (!mobile) {
  if (/Windows/i.test(platform)) {
    showPlatform("Windows", "windows11", "windows-x86_64.zip");
  } else if (/Mac/i.test(platform) && navigator.maxTouchPoints <= 1) {
    showPlatform("Mac", "apple", "macos-universal.dmg");
  } else if (/Linux/i.test(platform)) {
    showPlatform("Linux", "linux", "linux-x86_64.tar.gz");
  }
}
