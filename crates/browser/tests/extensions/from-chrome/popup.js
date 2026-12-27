// Prove that the popup sees the page behind it, then leave as a link would.
(async () => {
  const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
  addEventListener("keydown", async (event) => {
    if (event.key !== "o") return;
    const made = await chrome.tabs.create({ url: new URL("/opened", tab.url).href });
    await chrome.storage.local.set({ made: made.id });
    close();
  });
  await chrome.tabs.sendMessage(tab.id, "popup " + new URL(tab.url).pathname);
})();
