import { fetchNamed, type Remote } from '../data/remote';
import { parsePurchaseOrders } from './schemas';
import type { PurchaseOrder } from './types';

const ORDERS_URL = '/api/inventory/orders';

/// Every purchase order. The one read of the list, checked here: a 200
/// that is not it is a failed read, never no orders (backlog d0900959).
export function loadPurchaseOrders(): Promise<Exclude<Remote<ReadonlyArray<PurchaseOrder>>, { kind: 'loading' }>> {
  return fetchNamed(ORDERS_URL, parsePurchaseOrders);
}
