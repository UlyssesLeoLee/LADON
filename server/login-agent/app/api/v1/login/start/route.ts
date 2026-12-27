import { liveDeps, startSignIn } from '../../../../../lib/flow';

export const runtime = 'nodejs';
export const dynamic = 'force-dynamic';

export async function GET(request: Request): Promise<Response> {
  return startSignIn(request, liveDeps());
}
