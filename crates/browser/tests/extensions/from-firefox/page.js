(async () => {
  const reply = await browser.runtime.sendMessage(location.pathname);
  const filtered = await fetch("/blocked").then(() => "open", () => "blocked");
  document.documentElement.dataset.firefox = reply + " " + filtered;
  report();
})();
browser.runtime.onMessage.addListener((message) => {
  document.documentElement.dataset.clicked = message;
  report();
});
function report() {
  const { chrome, firefox, popup, clicked } = document.documentElement.dataset;
  document.title = [chrome, firefox, popup, clicked].join("|");
}
