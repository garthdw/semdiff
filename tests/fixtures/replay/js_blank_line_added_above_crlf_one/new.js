
declare function total<A, B>(value: A extends unknown ? { value: B } : never): B;


type Price = Amount<Amount<number>[]>;
