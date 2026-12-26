// Runs in Spotify's own page before its scripts: hands on what the page itself was answered.
// Tokens stay where they are; only the answers go out.
(() => {
  if (location.origin !== 'https://open.spotify.com' || window.top !== window) return;
  const LIMIT = 100;
  const real = window.fetch;
  const pipe = window.chrome.webview;
  const say = (m) => pipe.postMessage(m);
  // What an answer is, by its shape: the names of the requests change more often.
  const kinds = {
    home: (d) => d.home?.sectionContainer,
    playlist: (d) => d.playlistV2?.content?.items || d.playlistV2?.__typename === 'NotFound',
    album: (d) => d.albumUnion?.tracksV2?.items || d.albumUnion?.__typename === 'NotFound',
    artist: (d) => d.artistUnion?.discography?.topTracks || d.artistUnion?.__typename === 'NotFound',
    liked: (d) => d.me?.library?.tracks?.items,
    library: (d) => d.me?.libraryV3?.items,
    who: (d) => d.me?.profile?.name,
  };
  const asked = {};
  const kindOf = (d) => d && Object.keys(kinds).find((k) => kinds[k](d));

  window.fetch = function (input, init) {
    const answer = real.apply(this, arguments);
    try {
      if (String(input.url || input).includes('/pathfinder/') && typeof init?.body === 'string') {
        const body = JSON.parse(init.body);
        answer.then((r) => r.clone().json()).then(({ data }) => {
          const kind = kindOf(data);
          if (!kind || body.variables?.offset > 0) return;
          asked[kind] = { input, init, body };
          say({ kind, uri: body.variables?.uri || '', offset: 0, data });
        }).catch(() => {});
      }
    } catch {}
    return answer;
  };

  // The rest of a list: the page's own request once more, further down.
  pipe.addEventListener('message', async ({ data: { kind, offset } }) => {
    const { input, init, body } = asked[kind];
    const uri = body.variables.uri || '';
    try {
      const variables = { ...body.variables, offset, limit: LIMIT };
      const { signal, ...same } = init;
      const r = await real.call(window, input, { ...same, body: JSON.stringify({ ...body, variables }) });
      const { data } = await r.json();
      say({ kind, uri, offset, data: kindOf(data) === kind ? data : null });
    } catch {
      say({ kind, uri, offset, data: null });
    }
  });
})();
