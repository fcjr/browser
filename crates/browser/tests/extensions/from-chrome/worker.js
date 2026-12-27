importScripts("lib/greeting.js");
chrome.runtime.onMessage.addListener((message, sender, reply) => {
  chrome.storage.local.get({ count: 0 }, ({ count }) => {
    chrome.storage.local.set({ count: count + 1 });
    chrome.action.setBadgeText({ tabId: sender.tab.id, text: "c" });
    reply(greeting + message);
  });
  return true;
});
