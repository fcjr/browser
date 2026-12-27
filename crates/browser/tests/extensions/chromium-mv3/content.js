// The page probes request filtering in its own world before setting this attribute.
function check() {
  const result = document.body.dataset.filter;
  if (!result) return;
  observer.disconnect();
  document.title = "messaging " + result;
  chrome.runtime.sendMessage(location.pathname, value => {
    document.title = chrome.runtime.lastError?.message || result + "/" + value;
  });
}
const observer = new MutationObserver(check);
observer.observe(document.body, { attributes: true });
check();
