// The store's button would wait for a dialog that only Chrome has.
(install) => {
  const begin = (_details, done) => {
    if (navigator.userActivation.isActive) install();
    if (!done) return Promise.resolve("user_cancelled");
    setTimeout(done, 0, "user_cancelled");
  };
  addEventListener(
    "click",
    () => {
      const api = self.chrome?.webstorePrivate;
      if (api) api.beginInstallWithManifest3 = begin;
    },
    true,
  );
}
