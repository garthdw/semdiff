class Shading {
	setup( builder ) {
		this._shade = Fn( () => {
			const normalUV = uv.toVar();
			If( this._scale.lessThan( 1 ), () => {
				// Take the normal from the nearest texel to avoid dark rims.
				const far = depthOf( farthest, this._near, this._far ).toConst();
				If( near.div( far ).sub( 1 ).abs().greaterThan( 0.01 ), () => {
					normalUV.assign( uv.mul( size ).sub( 0.5 ).floor().add( offset ).div( size ) );
				} );
			} );
			isBackground( depth ).discard();
			// The per-frame hash moves the pattern over time.
			const jitterScale = this._frame.mul( 0.02 );
			const stepJitter = fract( noise( screen.add( this._offset ) ).add( rand( uv.add( jitterScale ) ) ) );
			// Each pass adds the light of one direction around the point.
			Loop( { start: int( 0 ), end: int( count ), type: 'int' }, ( { i } ) => {
				// Passes are spaced evenly around the point.
				light.addAssign( weight.mul( angle ) );
			} );
		} );
	}
}
