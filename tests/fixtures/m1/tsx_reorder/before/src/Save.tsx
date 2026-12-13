export function Save({ onSave, disabled }: Props) {
  return <Button onClick={onSave} variant="primary" disabled={disabled}>Save</Button>;
}

export function Cancel({ onCancel }: Props) {
  return (
    <Button
      onClick={onCancel}
      variant="secondary"
    >
      Cancel
    </Button>
  );
}
