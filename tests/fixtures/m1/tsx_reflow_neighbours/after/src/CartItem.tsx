export function CartItem({ item, onChange, onRemove }: ItemProps) {
  return (
    <div className="item">
      <Quantity
        value={item.quantity}
        max={item.stock}
        onChange={onChange}
      />
      <Button
        onClick={onRemove}
        aria-label={`Remove ${item.name}`}
      >
        Remove
      </Button>
    </div>
  );
}
