import { dashboard } from './dashboard.mjs';
import html from './dashboard.html';

export default {
  async fetch(request, env) {
    if (!/^\/(?:dashboard\/?)?$/.test(new URL(request.url).pathname)) {
      return new Response(null, { status:404 });
    }
    return dashboard(request, env, html);
  }
};
