import { finishSignIn, liveDeps } from '../../../../../lib/flow';

export const runtime = 'nodejs';
export const dynamic = 'force-dynamic';

export async function GET(request: Request): Promise<Response> {
  return finishSignIn(request, liveDeps());
}
