chrome.runtime.sendMessage(location.pathname, (reply) => {
  document.documentElement.dataset.chrome = reply;
  report();
});
chrome.runtime.onMessage.addListener((message) => {
  document.documentElement.dataset.popup = message;
  report();
});
function report() {
  const { chrome, firefox, popup, clicked } = document.documentElement.dataset;
  document.title = [chrome, firefox, popup, clicked].join("|");
}
