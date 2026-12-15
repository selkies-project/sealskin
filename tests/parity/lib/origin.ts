/**
 * Everything a server under test fetches, answered by the run itself: the
 * application store with its logos and autostart scripts, and what the
 * dashboard's widgets read. The files under `fixtures/origin` are served by
 * path, a text file with `{{origin}}` standing for this listener's address,
 * so a fixture can name another; a path with no file answers 404.
 * @module
 */

import fs from 'node:fs';
import http from 'node:http';
import path from 'node:path';

const MEDIA_TYPES: Readonly<Record<string, string>> = {
  '.yml': 'text/yaml; charset=utf-8',
  '.json': 'application/json',
  '.xml': 'application/rss+xml; charset=utf-8',
  '.ics': 'text/calendar; charset=utf-8',
  '.html': 'text/html; charset=utf-8',
  '.txt': 'text/plain; charset=utf-8',
  '.png': 'image/png',
};

/** The listener, and what it was asked for. */
export class Origin {
  /** `http://127.0.0.1:<port>`. */
  readonly url: string;
  /** Every request so far, as `METHOD /path`. */
  readonly seen: string[] = [];
  private readonly _server: http.Server;

  private constructor(server: http.Server, url: string) {
    this._server = server;
    this.url = url;
  }

  /**
   * Serve a directory of fixtures on a free loopback port.
   * @param root The directory.
   * @returns The listener, listening.
   */
  static async start(root: string): Promise<Origin> {
    const server = http.createServer();
    await new Promise<void>((resolve) => { server.listen(0, '127.0.0.1', resolve); });
    const address = server.address();
    const port = typeof address === 'object' && address ? address.port : 0;
    const origin = new Origin(server, `http://127.0.0.1:${port}`);
    server.on('request', (request, response) => {
      const pathname = decodeURIComponent(new URL(request.url ?? '/', origin.url).pathname);
      origin.seen.push(`${request.method ?? 'GET'} ${pathname}`);
      const file = path.join(root, path.normalize(pathname));
      const extension = path.extname(file);
      const media = MEDIA_TYPES[extension] ?? (extension ? undefined : 'text/plain; charset=utf-8');
      if (!file.startsWith(root + path.sep) || !media || !fs.existsSync(file) || !fs.statSync(file).isFile()) {
        response.writeHead(404, { 'Content-Type': 'text/plain' }).end('Not found');
        return;
      }
      const bytes = fs.readFileSync(file);
      const body = media.startsWith('image/') ? bytes : Buffer.from(bytes.toString('utf8').replaceAll('{{origin}}', origin.url));
      response.writeHead(200, { 'Content-Type': media, 'Content-Length': body.length }).end(body);
    });
    return origin;
  }

  /** Stop listening. */
  async stop(): Promise<void> {
    this._server.closeAllConnections();
    await new Promise<void>((resolve) => { this._server.close(() => { resolve(); }); });
  }
}
