/**
 * @flow strict
 */

import type {Item} from './types';

export type Cart = {
  items: Array<Item>,
  total: number,
};

export function addItem(cart: Cart, item: Item): Cart {
  return {...cart, items: [...cart.items, item]};
}

export function CartTotal({cart}: {cart: Cart}): React.Node {
  return <span className="total">{cart.total}</span>;
}
