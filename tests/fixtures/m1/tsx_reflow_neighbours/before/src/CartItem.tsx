export function CartItem({ item, onChange, onRemove }: ItemProps) {
  return (
    <div className="item">
      <Quantity value={item.quantity} onChange={onChange} />
      <Button compact onClick={onRemove}>Remove</Button>
    </div>
  );
}
