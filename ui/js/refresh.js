//! How a tab answers the event stream with a refetch. Events come in bursts
//! -- one line an agent writes is one, and a usage reading can move many runs
//! at once -- and a read of the whole instance is not free, so no view calls
//! its loader straight from `onEvent`: it asks for a refresh here.

/// The shortest time between the first event of a burst and its refetch, and
/// so between two refetches of one view.
export const REFRESH_MS = 1500;

/// One refetch of `load` for a burst of events: at most one per `every`,
/// never one while another is still being answered, and none unless `wanted`
/// says the view is on screen in a browser tab someone can see. The first
/// event of a burst starts the clock and the rest ride along, so a steady
/// stream still refreshes every interval rather than never, as a trailing
/// debounce would.
///
/// `soon` is for events and polls. `now` is for a person opening the view: it
/// loads at once, whatever is under way, and events wait for its answer too.
export function refresher(load, { wanted, every = REFRESH_MS }) {
  let timer = null;
  let loading = 0;
  let asked = false;

  async function now(...args) {
    loading += 1;
    try {
      await load(...args);
    } catch (error) {
      console.warn("refresh failed", error);
    } finally {
      loading -= 1;
      if (asked && !loading) { asked = false; soon(); }
    }
  }

  function soon() {
    if (timer !== null || !wanted()) return;
    if (loading) { asked = true; return; }
    timer = setTimeout(() => {
      timer = null;
      if (document.hidden || !wanted()) return;
      if (loading) { asked = true; return; }
      void now();
    }, every);
  }

  return { now, soon };
}
