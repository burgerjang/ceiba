import unittest

from cartcalc import Cart


class CartTest(unittest.TestCase):
    def test_same_item_joins_one_line(self):
        cart = Cart()
        cart.add("pen", 1000)
        cart.add("pen", 1000, 2)
        self.assertEqual(len(cart.lines), 1)
        self.assertEqual(cart.lines[0].qty, 3)

    def test_subtotal_sums_all_lines(self):
        cart = Cart()
        cart.add("pen", 1000, 2)
        cart.add("book", 12000)
        self.assertEqual(cart.subtotal(), 14000)

    def test_small_order_pays_shipping(self):
        cart = Cart()
        cart.add("pen", 1000)
        self.assertEqual(cart.total(), 4000)

    def test_large_order_ships_free(self):
        cart = Cart()
        cart.add("bag", 30000)
        self.assertEqual(cart.total(), 30000)

    def test_empty_cart_costs_nothing(self):
        self.assertEqual(Cart().total(), 0)

    def test_bad_quantity_is_refused(self):
        with self.assertRaises(ValueError):
            Cart().add("pen", 1000, 0)


if __name__ == "__main__":
    unittest.main()
