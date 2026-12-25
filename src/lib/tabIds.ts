/** The ids of a panel's new tabs, each used once while the window is open. The id of a closed tab
 *  is not given out again (an answer still on its way to it would land in the new tab), and two
 *  tabs opened in one moment, before the list is drawn again, get two ids. `tabs`: those there at
 *  the start. */
export function tabIds(tabs: { id: number }[]): () => number {
  let last = Math.max(0, ...tabs.map((t) => t.id));
  return () => ++last;
}
