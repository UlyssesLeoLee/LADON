import { liveDeps } from '../../../../../lib/flow';
import { refreshSignIn } from '../../../../../lib/refresh';

export const runtime = 'nodejs';
export const dynamic = 'force-dynamic';

export async function POST(request: Request): Promise<Response> {
  return refreshSignIn(request, liveDeps());
}
