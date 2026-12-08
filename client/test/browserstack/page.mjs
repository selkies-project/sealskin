// The page the tests run in, and how a driver puts them there and reads them back.

// A secure context the browsers load unchanged: WebCrypto needs one, and nothing but the driver's script runs in it
export const ORIGIN = 'https://example.com/';

/** The script that runs `bundle` as an inline module on the loaded page (plain scripts only: Safari's driver does not resolve promises). */
export const inject = (bundle) =>
  `const script = document.createElement('script'); script.type = 'module'; script.textContent = ${JSON.stringify(bundle)}; document.head.append(script);`;

export const SECURE = `return JSON.stringify({ secure: window.isSecureContext, subtle: typeof (window.crypto && window.crypto.subtle) });`;

/** The report the bundle fills in, as JSON, or null before it exists. */
export const POLL = `return window.__e2ee ? JSON.stringify(window.__e2ee) : null;`;
