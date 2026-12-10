// SPDX-License-Identifier: GPL-2.0
/*
 * Samsung Galaxy A21s (SM-A217F, Exynos 850) 5-camera power-sequencing
 * and silicon Model-ID probe module.
 *
 * Powers each camera one at a time via S2MPB03 (i2c_5 @ 0x56), CMU_TOP
 * CIS_CLK0/1/2 (26 MHz MCLK), and Exynos 850 reset/select GPIOs, reads
 * the real silicon chip ID over hsi2c_0/1/2, and cleanly powers down.
 */
#include <linux/delay.h>
#include <linux/i2c.h>
#include <linux/io.h>
#include <linux/module.h>
#include <linux/of.h>
#include <linux/regulator/s2mpb03.h>

#define CMU_TOP_BASE		0x120e0000
#define CMU_TOP_SIZE		0x4000
#define PINCTRL_ALIVE_BASE	0x11850000
#define PINCTRL_PERI_BASE	0x139b0000
#define PINCTRL_SIZE		0x1000

/* Exynos 850 pin bank offsets (pinctrl-exynos-arm64.c) */
#define GPA2_OFF		0x040
#define GPA3_OFF		0x060
#define GPG1_OFF		0x080
#define GPG2_OFF		0x0a0
#define GPG3_OFF		0x0c0
#define GPC0_OFF		0x0e0

/* CMU_TOP CIS_CLK0/1/2 registers (cmucal-sfr.c) */
static const u32 cis_mux_off[3] = { 0x1008, 0x100c, 0x1010 };
static const u32 cis_div_off[3] = { 0x1814, 0x1818, 0x181c };
static const u32 cis_gat_off[3] = { 0x2010, 0x2014, 0x2018 };

static void __iomem *cmu_top;
static void __iomem *p_alive;
static void __iomem *p_peri;

static void pin_set_func(void __iomem *base, u32 bank_off, u32 pin, u32 func)
{
	u32 con = readl(base + bank_off);

	con &= ~(0xfu << (pin * 4));
	con |= (func & 0xfu) << (pin * 4);
	writel(con, base + bank_off);
}

static void gpio_out(void __iomem *base, u32 bank_off, u32 pin, int val)
{
	u32 dat;

	pin_set_func(base, bank_off, pin, 1); /* output */
	dat = readl(base + bank_off + 0x4);
	if (val)
		dat |= BIT(pin);
	else
		dat &= ~BIT(pin);
	writel(dat, base + bank_off + 0x4);
}

static void mclk_enable(int ch, bool on)
{
	u32 v;

	if (ch < 0 || ch > 2)
		return;

	if (on) {
		/* Select OSCCLK (26 MHz), div /1, ungate */
		v = readl(cmu_top + cis_mux_off[ch]);
		v &= ~BIT(0);
		writel(v, cmu_top + cis_mux_off[ch]);

		v = readl(cmu_top + cis_div_off[ch]);
		v &= ~0xfu;
		writel(v, cmu_top + cis_div_off[ch]);

		v = readl(cmu_top + cis_gat_off[ch]);
		v |= BIT(21);
		writel(v, cmu_top + cis_gat_off[ch]);

		pin_set_func(p_peri, GPC0_OFF, ch, 2); /* CIS_CLKx */
	} else {
		pin_set_func(p_peri, GPC0_OFF, ch, 0); /* input */
		v = readl(cmu_top + cis_gat_off[ch]);
		v &= ~BIT(21);
		writel(v, cmu_top + cis_gat_off[ch]);
	}
}

static struct i2c_adapter *find_i2c_by_node_name(const char *substr)
{
	struct device_node *np;
	struct i2c_adapter *adap = NULL;

	for_each_compatible_node(np, NULL, "samsung,exynos850-i2c") {
		if (strstr(np->full_name, substr)) {
			adap = of_find_i2c_adapter_by_node(np);
			of_node_put(np);
			return adap;
		}
	}
	for_each_compatible_node(np, NULL, "samsung,exynos850-hsi2c") {
		if (strstr(np->full_name, substr)) {
			adap = of_find_i2c_adapter_by_node(np);
			of_node_put(np);
			return adap;
		}
	}
	return NULL;
}

static int s2mpb03_ldo_set(struct i2c_adapter *pmic_adap, int ldo_num, bool on)
{
	u8 reg = S2MPB03_REG_LDO1_CTRL + (ldo_num - 1);
	u8 val = 0, wbuf[2];
	struct i2c_msg msgs[2] = {
		{ .addr = 0x56, .flags = 0, .len = 1, .buf = &reg },
		{ .addr = 0x56, .flags = I2C_M_RD, .len = 1, .buf = &val },
	};
	struct i2c_msg wmsg = { .addr = 0x56, .flags = 0, .len = 2, .buf = wbuf };
	int ret;

	ret = i2c_transfer(pmic_adap, msgs, 2);
	if (ret != 2)
		return ret < 0 ? ret : -EIO;

	if (on)
		val |= S2MPB03_LDO_ENABLE_MASK;
	else
		val &= ~S2MPB03_LDO_ENABLE_MASK;

	wbuf[0] = reg;
	wbuf[1] = val;
	ret = i2c_transfer(pmic_adap, &wmsg, 1);
	return ret == 1 ? 0 : (ret < 0 ? ret : -EIO);
}

static int cam_read_reg16(struct i2c_adapter *adap, u16 addr, u16 reg, u8 *out, u16 len)
{
	u8 rbuf[2] = { reg >> 8, reg & 0xff };
	struct i2c_msg msgs[2] = {
		{ .addr = addr, .flags = 0, .len = 2, .buf = rbuf },
		{ .addr = addr, .flags = I2C_M_RD, .len = len, .buf = out },
	};
	int ret = i2c_transfer(adap, msgs, 2);

	return ret == 2 ? 0 : (ret < 0 ? ret : -EIO);
}

static int cam_read_reg8(struct i2c_adapter *adap, u16 addr, u8 reg, u8 *out, u16 len)
{
	struct i2c_msg msgs[2] = {
		{ .addr = addr, .flags = 0, .len = 1, .buf = &reg },
		{ .addr = addr, .flags = I2C_M_RD, .len = len, .buf = out },
	};
	int ret = i2c_transfer(adap, msgs, 2);

	return ret == 2 ? 0 : (ret < 0 ? ret : -EIO);
}

static int __init a21s_cam_probe_init(void)
{
	struct i2c_adapter *a_pmic, *a_hsi0, *a_hsi1, *a_hsi2;
	u8 id[2];
	int ret;

	cmu_top = ioremap(CMU_TOP_BASE, CMU_TOP_SIZE);
	p_alive = ioremap(PINCTRL_ALIVE_BASE, PINCTRL_SIZE);
	p_peri  = ioremap(PINCTRL_PERI_BASE, PINCTRL_SIZE);
	if (!cmu_top || !p_alive || !p_peri)
		goto out_unmap;

	a_pmic = find_i2c_by_node_name("13880000");
	a_hsi0 = find_i2c_by_node_name("138a0000");
	a_hsi1 = find_i2c_by_node_name("138b0000");
	a_hsi2 = find_i2c_by_node_name("138c0000");
	pr_info("a21s-cam: adapters pmic=%d hsi0=%d hsi1=%d hsi2=%d\n",
		a_pmic ? a_pmic->nr : -1, a_hsi0 ? a_hsi0->nr : -1,
		a_hsi1 ? a_hsi1->nr : -1, a_hsi2 ? a_hsi2->nr : -1);
	if (!a_pmic || !a_hsi0 || !a_hsi1 || !a_hsi2)
		goto out_put;

	/* 1. Front 13MP HI1336 (hsi2c_0 @ 0x20, LDO7/LDO3/LDO2, MCLK1, rst gpa2-4) */
	gpio_out(p_alive, GPA2_OFF, 4, 0);
	s2mpb03_ldo_set(a_pmic, 7, true);
	s2mpb03_ldo_set(a_pmic, 3, true);
	s2mpb03_ldo_set(a_pmic, 2, true);
	gpio_out(p_peri, GPG2_OFF, 5, 1); /* mipi_sel1 */
	mclk_enable(1, true);
	msleep(5);
	gpio_out(p_alive, GPA2_OFF, 4, 1);
	msleep(10);
	memset(id, 0, sizeof(id));
	ret = cam_read_reg16(a_hsi0, 0x20, 0x0716, id, 2);
	pr_info("a21s-cam: [FRONT  HI1336 @0x20 on hsi2c_0] rc=%d id=0x%02x%02x (expect 0x1336)\n",
		ret, id[0], id[1]);
	gpio_out(p_alive, GPA2_OFF, 4, 0);
	mclk_enable(1, false);
	s2mpb03_ldo_set(a_pmic, 2, false);
	s2mpb03_ldo_set(a_pmic, 3, false);
	s2mpb03_ldo_set(a_pmic, 7, false);
	msleep(5);

	/* 2. Rear Main 48MP S5KGM2 (hsi2c_1 @ 0x2d, LDO6/LDO3/LDO1, MCLK0, rst gpa2-3) */
	gpio_out(p_alive, GPA2_OFF, 3, 0);
	s2mpb03_ldo_set(a_pmic, 6, true);
	s2mpb03_ldo_set(a_pmic, 3, true);
	s2mpb03_ldo_set(a_pmic, 1, true);
	mclk_enable(0, true);
	msleep(5);
	gpio_out(p_alive, GPA2_OFF, 3, 1);
	msleep(10);
	memset(id, 0, sizeof(id));
	ret = cam_read_reg16(a_hsi1, 0x2d, 0x0000, id, 2);
	pr_info("a21s-cam: [REAR   S5KGM2 @0x2d on hsi2c_1] rc=%d id=0x%02x%02x (expect 0x08d1)\n",
		ret, id[0], id[1]);
	/* Also try hsi2c_0 in case sensor_i2c_ch=0 maps to hsi2c_0 */
	if (ret) {
		ret = cam_read_reg16(a_hsi0, 0x2d, 0x0000, id, 2);
		pr_info("a21s-cam: [REAR   S5KGM2 @0x2d on hsi2c_0] rc=%d id=0x%02x%02x (expect 0x08d1)\n",
			ret, id[0], id[1]);
	}
	gpio_out(p_alive, GPA2_OFF, 3, 0);
	mclk_enable(0, false);
	s2mpb03_ldo_set(a_pmic, 1, false);
	s2mpb03_ldo_set(a_pmic, 3, false);
	s2mpb03_ldo_set(a_pmic, 6, false);
	msleep(5);

	/* 3. Rear Ultrawide 8MP S5K4HA (@0x2d) or SR846 (@0x21) on hsi2c_2, LDO5/LDO4/LDO3, MCLK2, rst gpa3-1 */
	gpio_out(p_alive, GPA3_OFF, 1, 0);
	s2mpb03_ldo_set(a_pmic, 5, true);
	s2mpb03_ldo_set(a_pmic, 4, true);
	s2mpb03_ldo_set(a_pmic, 3, true);
	gpio_out(p_peri, GPG2_OFF, 5, 0); /* mipi_sel1 */
	mclk_enable(2, true);
	msleep(5);
	gpio_out(p_alive, GPA3_OFF, 1, 1);
	msleep(10);
	memset(id, 0, sizeof(id));
	ret = cam_read_reg16(a_hsi2, 0x2d, 0x0000, id, 2);
	pr_info("a21s-cam: [UWIDE  S5K4HA @0x2d on hsi2c_2] rc=%d id=0x%02x%02x (expect 0x48a1)\n",
		ret, id[0], id[1]);
	memset(id, 0, sizeof(id));
	ret = cam_read_reg16(a_hsi2, 0x21, 0x0f16, id, 2);
	pr_info("a21s-cam: [UWIDE  SR846  @0x21 on hsi2c_2] rc=%d id=0x%02x%02x (expect 0x0846)\n",
		ret, id[0], id[1]);
	gpio_out(p_alive, GPA3_OFF, 1, 0);
	mclk_enable(2, false);
	s2mpb03_ldo_set(a_pmic, 3, false);
	s2mpb03_ldo_set(a_pmic, 4, false);
	s2mpb03_ldo_set(a_pmic, 5, false);
	msleep(5);

	/* 4. Rear Macro 2MP GC02M1 (@0x10 on hsi2c_2, gpg2-6 AVDD, gpg1-6 DVDD, LDO3 IOVDD, MCLK2, rst gpa3-3) */
	gpio_out(p_alive, GPA3_OFF, 3, 0);
	gpio_out(p_peri, GPG2_OFF, 6, 1);
	gpio_out(p_peri, GPG1_OFF, 6, 1);
	s2mpb03_ldo_set(a_pmic, 3, true);
	gpio_out(p_peri, GPG2_OFF, 7, 1); /* mipi_sel2 */
	mclk_enable(2, true);
	msleep(5);
	gpio_out(p_alive, GPA3_OFF, 3, 1);
	msleep(10);
	memset(id, 0, sizeof(id));
	ret = cam_read_reg8(a_hsi2, 0x10, 0xf0, id, 2);
	pr_info("a21s-cam: [MACRO  GC02M1 @0x10 on hsi2c_2] rc=%d id=0x%02x%02x (expect 0x02e0)\n",
		ret, id[0], id[1]);
	gpio_out(p_alive, GPA3_OFF, 3, 0);
	mclk_enable(2, false);
	s2mpb03_ldo_set(a_pmic, 3, false);
	gpio_out(p_peri, GPG1_OFF, 6, 0);
	gpio_out(p_peri, GPG2_OFF, 6, 0);
	msleep(5);

	/* 5. Rear Depth 2MP GC02M1 (@0x37 on hsi2c_2, gpg3-0 DVDD, LDO3 IOVDD, MCLK2, rst gpa2-7) */
	gpio_out(p_alive, GPA2_OFF, 7, 0);
	gpio_out(p_peri, GPG3_OFF, 0, 1);
	s2mpb03_ldo_set(a_pmic, 3, true);
	gpio_out(p_peri, GPG2_OFF, 7, 0); /* mipi_sel2 */
	mclk_enable(2, true);
	msleep(5);
	gpio_out(p_alive, GPA2_OFF, 7, 1);
	msleep(10);
	memset(id, 0, sizeof(id));
	ret = cam_read_reg8(a_hsi2, 0x37, 0xf0, id, 2);
	pr_info("a21s-cam: [DEPTH  GC02M1 @0x37 on hsi2c_2] rc=%d id=0x%02x%02x (expect 0x02e0)\n",
		ret, id[0], id[1]);
	gpio_out(p_alive, GPA2_OFF, 7, 0);
	mclk_enable(2, false);
	s2mpb03_ldo_set(a_pmic, 3, false);
	gpio_out(p_peri, GPG3_OFF, 0, 0);

out_put:
	if (a_pmic) i2c_put_adapter(a_pmic);
	if (a_hsi0) i2c_put_adapter(a_hsi0);
	if (a_hsi1) i2c_put_adapter(a_hsi1);
	if (a_hsi2) i2c_put_adapter(a_hsi2);
out_unmap:
	if (p_peri)  iounmap(p_peri);
	if (p_alive) iounmap(p_alive);
	if (cmu_top) iounmap(cmu_top);
	return -EAGAIN; /* one-shot probe */
}

module_init(a21s_cam_probe_init);
MODULE_DESCRIPTION("Samsung Galaxy A21s 5-camera silicon ID probe");
MODULE_LICENSE("GPL");
