'use strict';

const http = require('node:http');
const https = require('node:https');

// A wire limit for buffered JSON, above the bridge's per-operation limits.
const MAX_RESPONSE_BYTES = 16 * 1024 * 1024;

class RejectedResponse extends Error {}
class ResponseTooLarge extends RejectedResponse {}

async function receive(response, method, redirect) {
  const status = response.statusCode;
  const headers = new Headers();
  for (const [name, values] of Object.entries(response.headersDistinct)) {
    for (const value of values) headers.append(name, value);
  }
  if (status >= 300 && status < 400 && status !== 304) {
    // Only SSO inspects Location and Set-Cookie. Never forward a request
    // (including credentials or a write body) to the redirect destination.
    response.destroy();
    if (redirect !== 'manual') throw new RejectedResponse('Unexpected upstream redirect');
    return new Response(null, { status, headers });
  }

  const empty = method === 'HEAD' || status === 204 || status === 205 || status === 304;
  if (!empty && Number(headers.get('content-length')) > MAX_RESPONSE_BYTES) {
    response.destroy();
    throw new ResponseTooLarge('Upstream response exceeded its size limit');
  }
  const chunks = [];
  let bytes = 0;
  for await (const chunk of response) {
    bytes += chunk.length;
    if (bytes > MAX_RESPONSE_BYTES) throw new ResponseTooLarge('Upstream response exceeded its size limit');
    chunks.push(chunk);
  }
  if (!response.complete) throw new Error('Incomplete upstream response');
  return new Response(empty ? null : Buffer.concat(chunks, bytes), { status, headers });
}

// A failed connection must reject just this request, including when it
// closes between headers and the last body byte. Retry belongs to the caller.
async function request(target, { method = 'GET', headers, body, signal, redirect = 'error' }) {
  const url = new URL(target);
  if (!['http:', 'https:'].includes(url.protocol) || url.username || url.password) {
    throw new TypeError('Invalid upstream URL');
  }
  signal.throwIfAborted();
  const transport = url.protocol === 'https:' ? https : http;
  try {
    return await new Promise((resolve, reject) => {
      // Isolate each exchange from idle sockets left by a previous Team
      // instance. A write must never be replayed on a replacement socket.
      const req = transport.request(url, {
        method, headers: { 'accept-encoding': 'identity', ...headers }, signal, agent: false,
      }, (response) => {
        response.on('error', reject);
        receive(response, method, redirect).then(resolve, reject);
      });
      req.on('error', reject);
      req.end(body);
    });
  } catch (error) {
    signal.throwIfAborted();
    if (error instanceof RejectedResponse) throw error;
    // Some handlers surface error messages. Keep socket details server-side.
    throw new Error('Upstream request failed', { cause: error });
  }
}

module.exports = { request, RejectedResponse, ResponseTooLarge };
