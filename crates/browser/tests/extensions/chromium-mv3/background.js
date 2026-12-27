chrome.runtime.onMessage.addListener((path, sender, reply) => {
  const key = String(sender.tab.id);
  chrome.storage.local.set({ [key]: path }, () => {
    chrome.storage.local.get(key, values => reply(key + values[key]));
  });
  return true;
});
