import unittest

from cartcalc import Cart


class CouponTest(unittest.TestCase):
    def test_coupon_takes_ten_percent_off_a_large_order(self):
        cart = Cart()
        cart.add("bag", 50000)
        self.assertEqual(cart.total(coupon="SAVE10"), 45000)

    def test_coupon_on_a_small_order_keeps_shipping(self):
        cart = Cart()
        cart.add("book", 10000)
        self.assertEqual(cart.total(coupon="SAVE10"), 12000)

    def test_discount_drops_fractions_of_a_won(self):
        cart = Cart()
        cart.add("gum", 999)
        self.assertEqual(cart.total(coupon="SAVE10"), 3900)

    def test_no_coupon_changes_nothing(self):
        cart = Cart()
        cart.add("book", 10000)
        self.assertEqual(cart.total(), 13000)
        self.assertEqual(cart.total(coupon=None), 13000)

    def test_unknown_coupon_is_refused(self):
        cart = Cart()
        cart.add("book", 10000)
        with self.assertRaises(ValueError):
            cart.total(coupon="FREE100")

    def test_empty_cart_with_coupon_costs_nothing(self):
        self.assertEqual(Cart().total(coupon="SAVE10"), 0)


if __name__ == "__main__":
    unittest.main()
