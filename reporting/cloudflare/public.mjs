import { collect } from '../collector.mjs';
import privacy from './privacy.html';

export default {
  async fetch(request, env) {
    const path = new URL(request.url).pathname;
    if (request.method === 'GET' && path === '/') {
      return new Response(privacy, { headers: {
        'Content-Type':'text/html; charset=utf-8',
        'Content-Security-Policy':"default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'",
        'Referrer-Policy':'no-referrer'
      }});
    }
    return collect(request, env.DB);
  }
};
