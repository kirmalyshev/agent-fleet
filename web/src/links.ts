/** An address from data becomes a link only when it is http(s). */
export const webUrl = (url: string) => /^https?:\/\//i.test(url);
