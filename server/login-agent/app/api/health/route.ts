import { readConfig } from '../../../lib/config';
import { jsonResponse } from '../../../lib/respond';

export const runtime = 'nodejs';
export const dynamic = 'force-dynamic';

export async function GET(): Promise<Response> {
  let configured = true;
  try {
    readConfig(process.env);
  } catch {
    configured = false;
  }
  return jsonResponse(200, { ok: true, service: 'ladon-login-agent', configured });
}
