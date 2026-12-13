export class Panel extends Component {
  constructor(owner: Component, id: string, widgetOptions: WidgetOptions) {
    super(owner, id);

    const { builder: sideMenuBuilder } = createWidget(this, {
      source: 'side-menu.ts',
      path: resolveWidgetPath('templates', 'side-menu.ts'),
      options: widgetOptions.props,
      widgetOverrideStyle: {
        // keep 2 columns because we could be adding a lot of menu rows.
        spacing: css.Distance.letters(500),
        columnSize: 1024,
        tone: sideMenuTone,
      },
    });

    MenuBuilder.attachItems(widgetOptions);

    const panelOptions = new WidgetOptions({
      ...widgetOptions.props,
      widgetStyle: {
        ...widgetOptions.props.widgetStyle,
        columnSize: 1024,
        spacing: css.Distance.columns(5),
      },
    });

    new KeyboardShortcutListeners(this, 'InteractionHandler', {
      options: panelOptions,
      keyTable,
    });
  }
}
