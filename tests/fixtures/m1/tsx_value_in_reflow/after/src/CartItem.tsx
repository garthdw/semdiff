export function RemoveButton({ item, onRemove }: ItemProps) {
  return (
    <Button
      variant="danger"
      onClick={onRemove}
      aria-label={`Remove ${item.name}`}
    >
      Remove
    </Button>
  );
}

export function saveItem(item: Item) {
  return request("/items", {
    method: "PUT",
    body: item.text,
    signal: timeout(5000),
  });
}

export function ClearButton({ onClear }: CartProps) {
  return (
    <Button
      variant="danger"
      onClick={onClear}
      aria-label="Remove every item"
    >
      Clear
    </Button>
  );
}

export function EditButton({ item, onEdit }: ItemProps) {
  return (
    <Button variant="plain" onClick={onEdit}>Edit</Button>
  );
}

export function SaveButton({ onSave }: CartProps) {
  return (
    <Button variant="danger" onClick={onSave}>Save</Button>
  );
}
