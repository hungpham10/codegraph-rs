use burn_tensor::IntoPadding;

#[test]
fn tuple_maps_to_last_two_dimensions() {
    let p: [(usize, usize); 4] = (1, 2, 3, 4).into_padding();
    assert_eq!(p, [(0, 0), (0, 0), (3, 4), (1, 2)]);
}

#[test]
fn tuple_maps_rank_two() {
    let p: [(usize, usize); 2] = (1, 2, 3, 4).into_padding();
    assert_eq!(p, [(3, 4), (1, 2)]);
}
