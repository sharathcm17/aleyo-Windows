const layer = document.createElement("div");
layer.style.cssText = "position:fixed;inset:0;pointer-events:none;z-index:2147483647;background:#ff9d3c;mix-blend-mode:multiply";
document.documentElement.append(layer);
const apply = (strength = 25) => (layer.style.opacity = strength / 100);
chrome.storage.local.get("strength").then((s) => apply(s.strength));
chrome.storage.onChanged.addListener((c) => c.strength && apply(c.strength.newValue));
