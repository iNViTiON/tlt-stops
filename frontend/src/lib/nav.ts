/** Client-side navigation: `App.svelte` listens for `popstate` and re-reads the path. */
export function go(path: string) {
  history.pushState({ app: true }, '', path);
  dispatchEvent(new PopStateEvent('popstate'));
}

/** Back to where the user came from, or the home page when this entry was opened directly. */
export function back() {
  if (history.state?.app) history.back();
  else go('/');
}
