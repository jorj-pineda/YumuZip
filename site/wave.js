// Draw the static sound wave once. The page works without JavaScript.
const wave = document.querySelector("#wave");
for (let i = 0; i < 42; i++) {
  const line = document.createElementNS(wave.namespaceURI, "path");
  const t = i / 41;
  line.setAttribute("d", `M0 ${512 - 46*t}
    C400 ${530 + 45*t} 545 ${590 - 75*t} 750 ${375 - 160*t}
    S1050 ${565 + 30*t} 1340 ${415 - 150*t}
    S1500 ${160 - 120*t} 1650 ${80 + 200*t}`);
  line.setAttribute("fill", "none");
  line.setAttribute("stroke", "url(#ink)");
  line.setAttribute("opacity", 0.25 + 0.55 * t);
  wave.append(line);
}
