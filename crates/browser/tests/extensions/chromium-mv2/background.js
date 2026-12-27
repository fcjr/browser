chrome.runtime.onMessage.addListener((path, sender, reply) => {
  const key = String(sender.tab.id);
  chrome.storage.local.set({ [key]: path }, () => {
    chrome.storage.local.get(key, values => reply(key + values[key]));
  });
  return true;
});

chrome.webRequest.onBeforeRequest.addListener(
  () => ({ cancel: true }),
  { urls: ["http://127.0.0.1/blocked"] },
  ["blocking"]
);
