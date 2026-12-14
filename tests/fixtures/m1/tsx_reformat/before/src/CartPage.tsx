import { Button, Card, Price, Quantity } from "./ui";

export function CartSummary({ items, total }: SummaryProps) {
  return (
    <section className="summary">
      <h2>Your cart</h2>
      <ul>
        {items.map((item) => (
          <li key={item.id}>{item.name}</li>
        ))}
      </ul>
      <Price amount={total} />
    </section>
  );
}

export function CartItem({ item, onChange, onRemove }: ItemProps) {
  return (
    <Card className="item">
      <Quantity value={item.quantity} onChange={onChange} />
      <Button
        variant="plain"
        onClick={onRemove}
        aria-label={`Remove ${item.name}`}
      >
        Remove
      </Button>
    </Card>
  );
}
