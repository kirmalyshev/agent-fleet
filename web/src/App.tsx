import {useCallback, useEffect, useState} from 'react';
import {readAddress, type Address} from './address.ts';
import {Frame} from './Frame.tsx';
import {forget} from './inboxStore.ts';
import {SignIn, type LinkFailure} from './SignIn.tsx';
import {keepView} from './taskView.ts';
import {LAST_TAB, TOKEN, forgetAnswers, load, save} from './storage.ts';

/** The hash as `takeAddress` last left it. */
let taken = '';

/** Reads the address, keeps what it brought, and wipes a token out of it. */
function takeAddress(): Address {
  const address = readAddress(location.hash, load(LAST_TAB));
  if (address.token) save(TOKEN, address.token);
  if (address.replace) history.replaceState(null, '', location.pathname + location.search + address.replace);
  save(LAST_TAB, address.tab);
  if (address.tab === 'tasks') keepView(address.card);
  taken = location.hash;
  return address;
}

// Once, before the first render: the address may hold a token.
const first = takeAddress();

export function App({onAppearance, linkFailure}: {onAppearance: (mode: 'light' | 'dark') => void; linkFailure: LinkFailure | null}) {
  const [address, setAddress] = useState(first);
  const [token, setToken] = useState(() => load(TOKEN));
  const [refused, setRefused] = useState(false);
  // A dead link says nothing over an old sign-in that still works, so none after signing out either.
  const [failure, setFailure] = useState(() => (load(TOKEN) ? null : linkFailure));

  useEffect(() => {
    const onHashChange = () => {
      // A one-time sign-in link opened over the board: only a load of the page takes its code.
      if (new URLSearchParams(location.hash.slice(1)).has('code')) return location.reload();
      const next = takeAddress();
      setAddress(next);
      if (next.token) {
        setRefused(false);
        setToken(next.token);
      }
    };
    window.addEventListener('hashchange', onHashChange);
    // The first draw comes after the page has loaded: an address changed in between had no one to hear it.
    if (location.hash !== taken) onHashChange();
    return () => window.removeEventListener('hashchange', onHashChange);
  }, []);

  // What another browser tab does to the token happens here too: signing out signs every one out.
  useEffect(() => {
    const onStorage = (event: StorageEvent) => {
      if (event.key !== null && event.key !== TOKEN) return;
      const next = load(TOKEN);
      if (!next) {
        forget();
        forgetAnswers();
      }
      setRefused(false);
      setToken(next);
    };
    window.addEventListener('storage', onStorage);
    return () => window.removeEventListener('storage', onStorage);
  }, []);

  const signIn = (next: string) => {
    setFailure(null);
    save(TOKEN, next);
    setRefused(false);
    setToken(next);
  };
  const signOut = useCallback(() => {
    save(TOKEN, null);
    forget();
    forgetAnswers();
    keepView(null);
    setToken(null);
  }, []);
  const onRefused = useCallback(() => {
    signOut();
    setRefused(true);
  }, [signOut]);

  if (!token) return <SignIn isRefused={refused} linkFailure={failure} onSignIn={signIn} />;
  return <Frame address={address} token={token} onRefused={onRefused} onSignOut={signOut} onAppearance={onAppearance} />;
}
