const input = document.getElementById("strength");
chrome.storage.local.get("strength").then((s) => (input.value = s.strength ?? 25));
input.oninput = () => chrome.storage.local.set({ strength: Number(input.value) });
