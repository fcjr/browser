browser.webRequest.onBeforeRequest.addListener(
  () => ({ cancel: true }),
  { urls: ["http://127.0.0.1/blocked"] },
  ["blocking"],
);
browser.browserAction.onClicked.addListener((tab) =>
  browser.tabs.sendMessage(tab.id, "clicked"),
);
browser.runtime.onMessage.addListener((message, sender) => {
  browser.browserAction.setBadgeText({ tabId: sender.tab.id, text: "f" });
  return Promise.resolve("background " + message);
});
