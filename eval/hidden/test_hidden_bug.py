import unittest

from cartcalc import Cart


class RemoveTest(unittest.TestCase):
    def test_removing_more_than_held_drops_the_item(self):
        cart = Cart()
        cart.add("pen", 1000, 2)
        cart.remove("pen", 5)
        self.assertEqual([line.name for line in cart.lines], [])
        self.assertEqual(cart.subtotal(), 0)
        self.assertEqual(cart.total(), 0)

    def test_removing_exactly_what_is_held_drops_the_item(self):
        cart = Cart()
        cart.add("pen", 1000, 2)
        cart.remove("pen", 2)
        self.assertEqual([line.name for line in cart.lines], [])
        self.assertEqual(cart.total(), 0)

    def test_removing_part_keeps_the_rest(self):
        cart = Cart()
        cart.add("pen", 1000, 3)
        cart.remove("pen")
        self.assertEqual(cart.lines[0].qty, 2)
        self.assertEqual(cart.subtotal(), 2000)

    def test_other_items_stay(self):
        cart = Cart()
        cart.add("pen", 1000, 1)
        cart.add("book", 12000, 1)
        cart.remove("pen", 3)
        self.assertEqual([line.name for line in cart.lines], ["book"])
        self.assertEqual(cart.total(), 15000)

    def test_unknown_item_still_raises(self):
        with self.assertRaises(KeyError):
            Cart().remove("pen")


if __name__ == "__main__":
    unittest.main()
