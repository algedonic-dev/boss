import type { Route } from '../../src/router';

/// THE PAGES THAT KEEP THEIR OWN SPACE UNDER THE TOP BAR, each with why.
/// Every other page takes the shared one, `.theme-exec` in styles.css
/// (backlog 81b33aec). Two checks read this one list: src/page-padding.test.ts,
/// which walks every branch App.svelte can draw, and
/// a-pages-title-clears-the-top-bar.mocked.spec.ts, which measures every
/// route in the browser. Both also fail on an entry that is no longer true.
/// The pixels are what each page had when it was named, 2026-12-27.
export const OWN_SPACE: Partial<Readonly<Record<Route['kind'], string>>> = {
  home: 'the System Model poster: its own 1100px column and type scale, 25px',
  systemTree: 'the tree floor: a drawing as tall as the window, under its own trail, 9px',
  systemStation: 'a station of that floor, opened: the same frame, so opening one does not jump, 12px',
  systemStationResources: 'the same station, opened on its pools: the same frame, 11px',
  dispatcherRules: 'the cascade graph: exactly one window tall, so 48px more would cost the graph, 17px',
};
