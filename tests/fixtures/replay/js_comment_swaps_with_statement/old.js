class Shading {
	setup( builder ) {
		this._shade = Fn( () => {
			If( this._scale.lessThan( 1 ), () => {
				If( near.div( far ).sub( 1 ).abs().greaterThan( 0.01 ), () => {
				} );
			} );
			// Each pass adds the light of one direction around the point.
			const jitterScale = this._frame.mul( 0.02 );
		} );
	}
}
