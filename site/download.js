// Only label desktop builds. iPadOS can report itself as a touch-capable Mac.
const ua = navigator.userAgent;
const platform = navigator.userAgentData?.platform || ua;
const mobile = navigator.userAgentData?.mobile || /Android|iPhone|iPad|iPod|Mobile|CrOS/i.test(ua);

function showPlatform(name, icon) {
  const label = document.getElementById("platform");
  label.textContent = `Download for ${name}`;
  const logo = new Image(20, 20);
  logo.alt = "";
  logo.src = `platforms/${icon}.svg`;
  label.before(logo);
}

if (!mobile) {
  if (/Windows/i.test(platform)) showPlatform("Windows", "windows11");
  else if (/Mac/i.test(platform) && navigator.maxTouchPoints <= 1) showPlatform("Mac", "apple");
  else if (/Linux/i.test(platform)) showPlatform("Linux", "linux");
}
