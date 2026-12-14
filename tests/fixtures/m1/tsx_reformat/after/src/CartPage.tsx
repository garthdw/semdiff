import { Button, Card, Price, Quantity } from "./ui";

export function CartSummary({ items, total }: SummaryProps) {
  return (
    <Card shadow="small">
      <section className="summary">
        <h2>Your cart</h2>
        <ul>
          {items.map((item) => (
            <li key={item.id}>{item.name}</li>
          ))}
        </ul>
        <Price amount={total} size="large" />
      </section>
    </Card>
  );
}

export function CartItem({ item, onChange, onRemove }: ItemProps) {
  return (
    <Card className="item">
      <Quantity
        value={item.quantity}
        max={item.product.stock}
        onChange={onChange}
      />
      <Button
        variant="danger"
        onClick={onRemove}
        aria-label={`Remove ${item.name}`}
      >
        Remove
      </Button>
    </Card>
  );
}
